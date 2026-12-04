//! The `PATH` a login shell running a command shows: what Claude Code's snapshot
//! (`bash -c -l SCRIPT`) writes as its `export PATH=` line, and checks.

#![cfg(windows)]

use std::process::{Command, Stdio};

/// `$PATH` as sill shows it, run with `args` (the command last) and Windows `path`.
fn shell_path(args: &[&str], path: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_sill"))
        .args(args)
        .env("PATH", path)
        .env_remove("SILL_NO_ENV_DEFAULTS")
        .stdin(Stdio::null())
        .output()
        .expect("run sill");
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

/// Claude Code's snapshot check: a `/usr/bin` or `/bin` entry, with only POSIX-style
/// entries (`/c/`, `/mingw64/`, `/ucrt64/`, `/clangarm64/`, `/usr/`, `/opt/`) before it.
fn claude_code_accepts(path: &str) -> bool {
    let entries: Vec<&str> = path.split(':').collect();
    let Some(at) = entries.iter().position(|e| *e == "/usr/bin" || *e == "/bin") else {
        return false;
    };
    entries[..at].iter().all(|e| {
        let b = e.as_bytes();
        (b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_lowercase() && b[2] == b'/')
            || ["/mingw64/", "/ucrt64/", "/clangarm64/", "/usr/", "/opt/"].iter().any(|p| e.starts_with(p))
    })
}

#[test]
fn snapshot_path_passes_claude_codes_check() {
    let path = shell_path(&["-c", "-l", "echo \"$PATH\""], r"C:\Windows\system32;C:\Windows");
    assert!(path.ends_with(":/usr/bin"), "{path}");
    assert!(claude_code_accepts(&path), "{path}");
}

#[test]
fn codex_login_form_gets_it_too() {
    let path = shell_path(&["-lc", "echo \"$PATH\""], r"C:\Windows");
    assert!(path.ends_with(":/usr/bin"), "{path}");
}

#[test]
fn not_added_twice() {
    let path = shell_path(&["-c", "-l", "echo \"$PATH\""], r"C:\Windows;/usr/bin");
    assert_eq!(path.matches("/usr/bin").count(), 1, "{path}");
}

#[test]
fn plain_command_path_is_unchanged() {
    let path = shell_path(&["-c", "echo \"$PATH\""], r"C:\Windows");
    assert!(!path.contains("/usr/bin"), "{path}");
}

#[test]
fn programs_still_resolve() {
    let out = shell_path(&["-c", "-l", "type -P cmd.exe >/dev/null && echo found"], r"C:\Windows\system32;C:\Windows");
    assert_eq!(out, "found");
}
