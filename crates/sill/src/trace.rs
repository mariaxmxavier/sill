//! `SILL_TRACE=<file>`: a JSON line per event, so what a harness actually ran can be read
//! back after the fact.
//!
//! Each invocation appends a `start` record when sill begins and an `exit` record when the
//! shell returns an exit code. Every record is one line written with a single append. A
//! start without an exit means the process was killed or is still running. Failures to
//! write are ignored, so tracing never changes what the shell prints or the code it
//! returns.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MILLIS_PER_DAY: i64 = 86_400_000;
const MAX_TRACE_BYTES: u64 = 5 * 1024 * 1024;
const TRACE_BACKUPS: usize = 3;
const MAX_ID_CHARS: usize = 128;

/// An invocation being traced, from [`start`] to [`TraceSession::finish`].
#[derive(Debug)]
pub struct TraceSession {
    path: PathBuf,
    pid: u32,
    started: Instant,
}

/// The agent session that owns an invocation, when the environment names one. `agent_path`
/// lists the agent ids nested below the session, outermost first; it is empty for a
/// top-level session.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Identity {
    agent: &'static str,
    session_id: String,
    agent_path: Vec<String>,
}

/// Starts tracing when `SILL_TRACE` names a file, and appends the `start` record.
///
/// When the environment names an agent session, the trace goes to the session's folder under
/// the logs root instead (see [`routed_path`]). Without one, `SILL_TRACE` is used as given.
///
/// Returns `None` when `SILL_TRACE` is unset or empty; nothing is written then.
///
/// # Errors
///
/// Does not fail. A file or directory that cannot be created or written is skipped silently.
///
/// # Panics
///
/// Does not panic.
pub fn start() -> Option<TraceSession> {
    let configured = std::env::var_os("SILL_TRACE").filter(|p| !p.is_empty())?;
    let routed = identity_from_env()
        .and_then(|identity| routed_path(Path::new(&configured), &identity).map(|p| (p, identity)));
    let (path, identity) = match routed {
        Some((path, identity)) => (path, Some(identity)),
        None => (PathBuf::from(configured), None),
    };
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let cwd = std::env::current_dir()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    let session = TraceSession {
        path,
        pid: std::process::id(),
        started: Instant::now(),
    };
    if let Some(dir) = session.path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    session.rotate_on_start();
    let argv: Vec<String> = args.iter().map(|a| json_string(a)).collect();
    let identity_fields = identity.map(|id| identity_fields(&id)).unwrap_or_default();
    session.append(&format!(
        "{{\"pid\":{},\"cwd\":{},\"argv\":[{}],\"ts\":{}{identity_fields},\"event\":\"start\"}}\n",
        session.pid,
        json_string(&cwd),
        argv.join(","),
        json_string(&rfc3339_now()),
    ));
    Some(session)
}

/// Reads the agent session from the environment.
///
/// Claude's session is `CLAUDE_CODE_SESSION_ID`. Codex's session is `CODEX_SESSION_ID` (the
/// root session); a `CODEX_THREAD_ID` that differs from it is the innermost agent segment.
/// Without a session id there is no identity. `SILL_AGENT_PATH` adds segments below the
/// session. `SILL_PARENT_SESSION_ID` is a one-segment alias: it names the root, and the native
/// session becomes the segment below it.
fn identity_from_env() -> Option<Identity> {
    let env_id = |name: &str| std::env::var(name).ok().and_then(|v| sanitize_id(&v));
    let (agent, session_id, mut agent_path) =
        if let Some(session) = env_id("CLAUDE_CODE_SESSION_ID") {
            ("claude", session, Vec::new())
        } else {
            let root = env_id("CODEX_SESSION_ID")?;
            let thread = env_id("CODEX_THREAD_ID").filter(|thread| *thread != root);
            ("codex", root, thread.into_iter().collect())
        };
    if let Some(parent) = env_id("SILL_PARENT_SESSION_ID").filter(|p| *p != session_id) {
        agent_path.insert(0, session_id);
        agent_path.extend(agent_path_from_env());
        return Some(Identity {
            agent,
            session_id: parent,
            agent_path,
        });
    }
    agent_path.extend(agent_path_from_env());
    Some(Identity {
        agent,
        session_id,
        agent_path,
    })
}

/// The segments of `SILL_AGENT_PATH`, a `/`-separated chain of agent ids below the session.
fn agent_path_from_env() -> Vec<String> {
    std::env::var("SILL_AGENT_PATH")
        .map(|raw| parse_agent_path(&raw))
        .unwrap_or_default()
}

/// Splits a `/`-separated agent path. Each segment is sanitized, and segments that are empty
/// or only dots (`.`, `..`) are dropped, so a path can never climb above its session.
fn parse_agent_path(raw: &str) -> Vec<String> {
    raw.split('/').filter_map(sanitize_id).collect()
}

/// Keeps `[A-Za-z0-9._-]` and maps every other character to `_`. Ids that are empty or only
/// dots are rejected, so an id can never name the parent directory.
fn sanitize_id(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .take(MAX_ID_CHARS)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    (!clean.chars().all(|c| c == '.')).then_some(clean)
}

/// The per-session trace file, derived from `SILL_TRACE` = `<logs>/shell/sill/invocations.jsonl`:
/// `<logs>/sessions/<agent>/<session>/shell/sill/invocations.jsonl`, or, for each agent
/// segment `<seg>` of the path, `.../agents/<seg>` before `/shell/sill/...`.
/// Returns `None` when `SILL_TRACE` does not have the ADR 0003 shape, so the flat file is used.
fn routed_path(trace: &Path, identity: &Identity) -> Option<PathBuf> {
    let sill_dir = trace.parent()?;
    let shell_dir = sill_dir.parent()?;
    let logs = shell_dir.parent()?;
    if trace.file_name() != Some(OsStr::new("invocations.jsonl"))
        || sill_dir.file_name() != Some(OsStr::new("sill"))
        || shell_dir.file_name() != Some(OsStr::new("shell"))
    {
        return None;
    }
    let mut session_dir = logs
        .join("sessions")
        .join(identity.agent)
        .join(&identity.session_id);
    for segment in &identity.agent_path {
        session_dir = session_dir.join("agents").join(segment);
    }
    Some(
        session_dir
            .join("shell")
            .join("sill")
            .join("invocations.jsonl"),
    )
}

/// The optional identity fields of a `start` record, each with a leading comma.
fn identity_fields(identity: &Identity) -> String {
    let mut fields = format!(
        ",\"agent\":{},\"session_id\":{}",
        json_string(identity.agent),
        json_string(&identity.session_id),
    );
    if !identity.agent_path.is_empty() {
        let _ = write!(
            fields,
            ",\"agent_path\":{}",
            json_string(&identity.agent_path.join("/")),
        );
    }
    fields
}

impl TraceSession {
    /// Rotates an oversized trace before this process writes its start record.
    ///
    /// Errors are ignored just like trace append errors. Rotation happens only at start,
    /// keeping this process's start and exit records together when no other process races it.
    fn rotate_on_start(&self) {
        let path = self.path.as_path();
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
            .open(&self.path)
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
