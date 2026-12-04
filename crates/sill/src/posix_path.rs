//! A `/usr/bin` entry on `PATH` for a login shell running a command (`bash -c -l SCRIPT`,
//! `bash -lc SCRIPT`), so Claude Code accepts the shell snapshot it makes that way.
//!
//! Claude Code writes the snapshot's `export PATH=` line from the shell's `$PATH` and then
//! checks it: the entries must include `/usr/bin` or `/bin`, and every entry before that one
//! must be POSIX-style (`/c/...`, `/usr/...`, ...). Sill already shows Windows directories
//! as `/c/...`, but Windows has no `/usr/bin`, so the snapshot was rejected and skipped.
//!
//! The entry is added last, so it never shadows a real directory, and only when no
//! `/usr/bin` or `/bin` entry is present. It names no directory on Windows (`\usr\bin` on
//! the current drive), so a lookup there finds nothing and costs nothing else. Other
//! invocations are left alone, and `SILL_NO_ENV_DEFAULTS=1` turns this off.

use std::ffi::{OsStr, OsString};

/// The entry added to `PATH`.
const SYSTEM_DIR: &str = "/usr/bin";

/// Adds [`SYSTEM_DIR`] to the process's `PATH` when `args` (without the program name) start
/// a login shell that runs a command, and the entry is missing.
///
/// # Errors
///
/// Does not fail.
///
/// # Panics
///
/// Does not panic.
pub(crate) fn apply(args: &[String]) {
    if std::env::var_os("SILL_NO_ENV_DEFAULTS").is_some_and(|v| !v.is_empty() && v != "0") {
        return;
    }
    if !is_login_command(args) {
        return;
    }
    let current = std::env::var_os("PATH").unwrap_or_default();
    if let Some(path) = with_system_dir(&current) {
        // SAFETY: called first thing in `main`, before the shell starts any threads.
        unsafe { std::env::set_var("PATH", path) };
    }
}

/// Whether the shell options in `args` ask for a login shell (`-l`, `--login`) that runs a
/// command (`-c`), in any order and clustering (`-c -l`, `-lc`, `-cl`). Options end at the
/// first argument that isn't one, or at `--`.
fn is_login_command(args: &[String]) -> bool {
    let (mut login, mut command) = (false, false);
    for arg in args {
        if arg == "--" || !(arg.starts_with('-') || arg.starts_with('+')) || arg == "-" {
            break;
        }
        if arg == "--login" {
            login = true;
        } else if let Some(flags) = arg.strip_prefix('-').filter(|f| !f.starts_with('-')) {
            login |= flags.contains('l');
            command |= flags.contains('c');
        }
    }
    login && command
}

/// `path` (a Windows `PATH`, `;`-separated) with [`SYSTEM_DIR`] appended, or `None` when it
/// already has a `/usr/bin` or `/bin` entry.
fn with_system_dir(path: &OsStr) -> Option<OsString> {
    let text = path.to_string_lossy();
    if text.split(';').any(|entry| matches!(entry.trim_end_matches('/'), "/usr/bin" | "/bin")) {
        return None;
    }
    let mut out = path.to_owned();
    if !text.is_empty() && !text.ends_with(';') {
        out.push(";");
    }
    out.push(SYSTEM_DIR);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{is_login_command, with_system_dir};
    use std::ffi::OsStr;

    fn login_command(args: &[&str]) -> bool {
        is_login_command(&args.iter().map(|&a| a.to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn claude_code_snapshot_and_codex_forms_are_login_commands() {
        assert!(login_command(&["-c", "-l", "echo"]));
        assert!(login_command(&["-lc", "echo"]));
        assert!(login_command(&["-cl", "echo"]));
        assert!(login_command(&["--login", "-c", "echo"]));
        assert!(login_command(&["--norc", "-c", "-l", "echo"]));
    }

    #[test]
    fn other_invocations_are_not() {
        assert!(!login_command(&["-c", "echo -l"]));
        assert!(!login_command(&["-l"]));
        assert!(!login_command(&["script.sh", "-lc"]));
        assert!(!login_command(&["--", "-lc", "x"]));
        assert!(!login_command(&["--version"]));
        assert!(!login_command(&[]));
    }

    #[test]
    fn appends_the_entry_last() {
        assert_eq!(with_system_dir(OsStr::new(r"C:\Windows;C:\x")).unwrap(), r"C:\Windows;C:\x;/usr/bin");
        assert_eq!(with_system_dir(OsStr::new(r"C:\Windows;")).unwrap(), r"C:\Windows;/usr/bin");
        assert_eq!(with_system_dir(OsStr::new("")).unwrap(), "/usr/bin");
    }

    #[test]
    fn keeps_a_path_that_has_it() {
        assert_eq!(with_system_dir(OsStr::new(r"C:\Windows;/usr/bin")), None);
        assert_eq!(with_system_dir(OsStr::new(r"/bin;C:\Windows")), None);
        assert_eq!(with_system_dir(OsStr::new(r"C:\Windows;/usr/bin/")), None);
    }

    #[test]
    fn a_windows_usr_bin_is_not_the_entry() {
        assert!(with_system_dir(OsStr::new(r"F:\Git\usr\bin")).is_some());
    }
}
