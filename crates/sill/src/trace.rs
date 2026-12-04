//! `SILL_TRACE=<file>`: a JSON line per event, so what a harness actually ran can be read
//! back after the fact.
//!
//! Each invocation appends a `start` record when sill begins and an `exit` record when the
//! shell returns an exit code. Every record is one line written with a single append. A
//! start without an exit means the process was killed or is still running. Failures to
//! write are ignored, so tracing never changes what the shell prints or the code it
//! returns.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MILLIS_PER_DAY: i64 = 86_400_000;
const MAX_TRACE_BYTES: u64 = 5 * 1024 * 1024;
const TRACE_BACKUPS: usize = 3;

/// An invocation being traced, from [`start`] to [`TraceSession::finish`].
#[derive(Debug)]
pub struct TraceSession {
    path: OsString,
    pid: u32,
    started: Instant,
}

/// Starts tracing when `SILL_TRACE` names a file, and appends the `start` record.
///
/// Returns `None` when `SILL_TRACE` is unset or empty; nothing is written then.
///
/// # Errors
///
/// Does not fail. A file that cannot be opened or written is skipped silently.
///
/// # Panics
///
/// Does not panic.
pub fn start() -> Option<TraceSession> {
    let path = std::env::var_os("SILL_TRACE").filter(|p| !p.is_empty())?;
    let args: Vec<String> =
        std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let session = TraceSession { path, pid: std::process::id(), started: Instant::now() };
    session.rotate_on_start();
    let argv: Vec<String> = args.iter().map(|a| json_string(a)).collect();
    session.append(&format!(
        "{{\"pid\":{},\"cwd\":{},\"argv\":[{}],\"ts\":{},\"event\":\"start\"}}\n",
        session.pid,
        json_string(&cwd),
        argv.join(","),
        json_string(&rfc3339_now()),
    ));
    Some(session)
}

impl TraceSession {
    /// Rotates an oversized trace before this process writes its start record.
    ///
    /// Errors are ignored just like trace append errors. Rotation happens only at start,
    /// keeping this process's start and exit records together when no other process races it.
    fn rotate_on_start(&self) {
        let path = Path::new(&self.path);
        let Ok(metadata) = std::fs::metadata(path) else {
            return;
        };
        if !metadata.is_file() || metadata.len() < MAX_TRACE_BYTES || TRACE_BACKUPS == 0 {
            return;
        }
        for index in (1..TRACE_BACKUPS).rev() {
            let source = rotated_path(path, index);
            if !source.exists() {
                continue;
            }
            let destination = rotated_path(path, index + 1);
            if destination.exists() && std::fs::remove_file(&destination).is_err() {
                return;
            }
            if std::fs::rename(source, destination).is_err() {
                return;
            }
        }
        let _ = std::fs::rename(path, rotated_path(path, 1));
    }

    /// Appends the `exit` record: the code the shell returns, and the time since
    /// [`start`] measured on a monotonic clock.
    ///
    /// # Errors
    ///
    /// Does not fail. A file that cannot be written is skipped silently.
    ///
    /// # Panics
    ///
    /// Does not panic.
    pub fn finish(self, exit_code: i32) {
        let duration_ms = self.started.elapsed().as_millis();
        self.append(&format!(
            "{{\"ts\":{},\"pid\":{},\"event\":\"exit\",\"exit_code\":{exit_code},\"duration_ms\":{duration_ms}}}\n",
            json_string(&rfc3339_now()),
            self.pid,
        ));
    }

    /// Appends one line to the trace file, creating it if needed.
    fn append(&self, line: &str) {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(Path::new(&self.path))
        {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

fn rotated_path(path: &Path, index: usize) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

/// A JSON string literal: quotes and backslashes escaped, control characters as `\u00XX`.
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The current time as RFC 3339 UTC with millisecond precision. A clock set before 1970
/// reads as the epoch.
fn rfc3339_now() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    format_rfc3339(ms)
}

/// Formats milliseconds since the Unix epoch as RFC 3339 UTC, e.g.
/// `2026-12-04T00:00:00.000Z`.
fn format_rfc3339(unix_ms: i64) -> String {
    let (year, month, day) = civil_from_days(unix_ms.div_euclid(MILLIS_PER_DAY));
    let of_day = unix_ms.rem_euclid(MILLIS_PER_DAY);
    let (hour, minute) = (of_day / 3_600_000, of_day / 60_000 % 60);
    let (second, milli) = (of_day / 1000 % 60, of_day % 1000);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{milli:03}Z")
}

/// The proleptic Gregorian date of a day count since 1970-01-01 (Howard Hinnant's
/// `civil_from_days`): `(year, month 1-12, day 1-31)`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097; // day of the 400-year era, [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // year of era
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // day of year from March 1
    let mp = (5 * doy + 2) / 153; // month from March, [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

#[cfg(test)]
mod tests {
    use super::{format_rfc3339, json_string};

    #[test]
    fn epoch_is_1970() {
        assert_eq!(format_rfc3339(0), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn one_millisecond_before_the_epoch() {
        assert_eq!(format_rfc3339(-1), "1969-12-31T23:59:59.999Z");
    }

    #[test]
    fn leap_day_2000_with_milliseconds() {
        assert_eq!(format_rfc3339(951_827_696_789), "2000-02-29T12:34:56.789Z");
    }

    #[test]
    fn last_moment_of_leap_day_2024() {
        assert_eq!(
            format_rfc3339(1_709_251_199_999),
            "2024-02-29T23:59:59.999Z"
        );
    }

    #[test]
    fn start_of_2026_12_04() {
        assert_eq!(
            format_rfc3339(1_796_342_400_000),
            "2026-12-04T00:00:00.000Z"
        );
    }

    #[test]
    fn json_escapes_quotes_backslashes_and_controls() {
        assert_eq!(json_string(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(json_string("\u{1}\n"), r#""\u0001\u000a""#);
    }

    #[test]
    fn json_keeps_non_ascii_text() {
        assert_eq!(json_string("héllo"), "\"héllo\"");
    }
}
