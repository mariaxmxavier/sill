//! `SILL_TRACE`: the start and exit records sill appends, run against the real binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

/// A trace file of its own for each test, removed first so earlier runs don't count.
fn trace_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sill-trace-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create trace dir");
    let path = dir.join(format!("{name}.jsonl"));
    let _ = std::fs::remove_file(&path);
    path
}

/// Runs `sill` with `args`, `SILL_TRACE` set to `trace` (or removed when `None`).
fn sill(args: &[&str], trace: Option<&Path>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sill"));
    cmd.args(args).stdin(Stdio::null());
    match trace {
        Some(path) => cmd.env("SILL_TRACE", path),
        None => cmd.env_remove("SILL_TRACE"),
    };
    cmd.output().expect("run sill")
}

/// The trace file's records, one JSON object per line.
fn records(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).expect("read trace file");
    text.lines()
        .map(|l| serde_json::from_str(l).expect("each line is JSON"))
        .collect()
}

/// The keys of a JSON object, in the order they were written.
fn keys(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(i) = rest.find("\":") {
        let key_start = rest[..i].rfind(['{', ',']).expect("key start") + 2;
        out.push(rest[key_start..i].to_owned());
        rest = &rest[i + 2..];
        // Skip a string value, so its contents aren't read as keys.
        if rest.starts_with('"') {
            let mut escaped = false;
            let end = rest[1..]
                .char_indices()
                .find(|&(_, c)| {
                    let close = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    close
                })
                .expect("string end")
                .0;
            rest = &rest[end + 2..];
        } else if rest.starts_with('[') {
            rest = &rest[rest.find(']').expect("array end")..];
        }
    }
    out
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ`, with each field in range.
fn is_rfc3339_ms_utc(ts: &str) -> bool {
    let b = ts.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    let num = |r: std::ops::Range<usize>| ts[r].parse::<u32>().unwrap_or(99);
    b.len() == 24
        && digits(0..4)
        && b[4] == b'-'
        && digits(5..7)
        && b[7] == b'-'
        && digits(8..10)
        && b[10] == b'T'
        && digits(11..13)
        && b[13] == b':'
        && digits(14..16)
        && b[16] == b':'
        && digits(17..19)
        && b[19] == b'.'
        && digits(20..23)
        && b[23] == b'Z'
        && (1..=12).contains(&num(5..7))
        && (1..=31).contains(&num(8..10))
        && num(11..13) < 24
        && num(14..16) < 60
        && num(17..19) < 60
}

#[test]
fn start_record_has_every_field_in_order() {
    let path = trace_path("start");
    let out = sill(&["--norc", "--noprofile", "-c", "true"], Some(&path));
    assert_eq!(out.status.code(), Some(0));
    let text = std::fs::read_to_string(&path).unwrap();
    let first = text.lines().next().expect("a start record");
    assert_eq!(keys(first), ["pid", "cwd", "argv", "ts", "event"]);
    let start = &records(&path)[0];
    assert_eq!(start["event"], "start");
    assert!(start["pid"].as_u64().is_some_and(|p| p > 0));
    assert!(start["cwd"].as_str().is_some_and(|c| !c.is_empty()));
    let argv: Vec<&str> = start["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert_eq!(&argv[1..], ["--norc", "--noprofile", "-c", "true"]);
    let ts = start["ts"].as_str().unwrap();
    assert!(is_rfc3339_ms_utc(ts), "ts {ts:?}");
}

#[test]
fn exit_record_matches_pid_and_exit_code() {
    let path = trace_path("exit7");
    let out = sill(&["--norc", "--noprofile", "-c", "exit 7"], Some(&path));
    assert_eq!(out.status.code(), Some(7));
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(
        keys(lines[1]),
        ["ts", "pid", "event", "exit_code", "duration_ms"]
    );
    let recs = records(&path);
    let (start, exit) = (&recs[0], &recs[1]);
    assert_eq!(exit["event"], "exit");
    assert_eq!(exit["pid"], start["pid"]);
    assert_eq!(exit["exit_code"], 7);
    assert!(exit["duration_ms"].as_u64().is_some());
    assert!(is_rfc3339_ms_utc(exit["ts"].as_str().unwrap()));
    assert!(exit["ts"].as_str().unwrap() >= start["ts"].as_str().unwrap());
}

#[test]
fn exit_record_for_a_login_shell() {
    let path = trace_path("login");
    let out = sill(&["-lc", "exit 7"], Some(&path));
    assert_eq!(out.status.code(), Some(7));
    let recs = records(&path);
    assert_eq!(recs.len(), 2);
    assert_eq!(recs[1]["exit_code"], 7);
}

#[test]
fn duration_covers_the_command() {
    let path = trace_path("sleep");
    let out = sill(&["--norc", "--noprofile", "-c", "sleep 1"], Some(&path));
    assert_eq!(out.status.code(), Some(0));
    // `sleep` is a bundled tool: sill runs itself for it, and that run is traced as well.
    let recs = records(&path);
    let pid = &recs[0]["pid"];
    let exit = recs
        .iter()
        .find(|r| r["event"] == "exit" && &r["pid"] == pid)
        .expect("exit");
    assert_eq!(exit["exit_code"], 0);
    let ms = exit["duration_ms"].as_u64().unwrap();
    assert!(ms >= 1000, "duration_ms {ms}");
}

#[test]
fn version_is_traced_too() {
    let path = trace_path("version");
    let out = sill(&["--version"], Some(&path));
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("sill "));
    let recs = records(&path);
    assert_eq!(recs.len(), 2);
    assert_eq!(recs[1]["exit_code"], 0);
}

#[test]
fn old_fields_keep_their_form() {
    // Before the exit record, a line was exactly {"pid":N,"cwd":"..","argv":[..]}; a reader
    // of that schema finds the same values, written the same way, at the start of the line.
    let path = trace_path("old");
    let dir = trace_path("old-cwd").with_extension("");
    std::fs::create_dir_all(&dir).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sill"));
    cmd.args(["--norc", "--noprofile", "-c", "true"])
        .current_dir(&dir)
        .env("SILL_TRACE", &path);
    assert_eq!(cmd.output().unwrap().status.code(), Some(0));
    let text = std::fs::read_to_string(&path).unwrap();
    let line = text.lines().next().unwrap();
    let start = &records(&path)[0];
    let quote = |s: &str| serde_json::to_string(s).unwrap();
    let argv: Vec<String> = start["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| quote(a.as_str().unwrap()))
        .collect();
    let old = format!(
        "{{\"pid\":{},\"cwd\":{},\"argv\":[{}]",
        start["pid"],
        quote(&dir.to_string_lossy()),
        argv.join(",")
    );
    assert!(line.starts_with(&old), "{line}\nexpected prefix {old}");
}

#[test]
fn unset_or_empty_writes_nothing() {
    let path = trace_path("unset");
    let out = sill(&["--norc", "--noprofile", "-c", "echo hi; exit 3"], None);
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "hi");
    assert!(!path.exists());

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sill"));
    cmd.args(["--norc", "--noprofile", "-c", "exit 4"])
        .env("SILL_TRACE", "");
    assert_eq!(cmd.output().unwrap().status.code(), Some(4));
}

#[test]
fn unwritable_trace_changes_nothing() {
    // A directory can't be opened for appending.
    let dir = trace_path("is-a-dir").with_extension("");
    std::fs::create_dir_all(&dir).unwrap();
    let out = sill(&["--norc", "--noprofile", "-c", "echo out; echo err >&2; exit 5"], Some(&dir));
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "out");
    assert_eq!(String::from_utf8_lossy(&out.stderr).trim_end(), "err");
}

#[test]
fn arguments_are_escaped_as_json() {
    let path = trace_path("escape");
    let script = "x='q\"uote \\back héllo 日本'; exit 0";
    let out = sill(&["--norc", "--noprofile", "-c", script], Some(&path));
    assert_eq!(out.status.code(), Some(0));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains(r#"q\"uote \\back héllo 日本"#), "{text}");
    let start = &records(&path)[0];
    assert_eq!(start["argv"].as_array().unwrap().last().unwrap(), script);
}

#[test]
fn oversized_trace_rotates_on_start_and_retains_three_backups() {
    let path = trace_path("rotate");
    let old = vec![b'x'; 5 * 1024 * 1024];
    std::fs::write(&path, &old).unwrap();
    std::fs::write(path.with_extension("jsonl.1"), "backup1").unwrap();
    std::fs::write(path.with_extension("jsonl.2"), "backup2").unwrap();
    std::fs::write(path.with_extension("jsonl.3"), "backup3").unwrap();

    let out = sill(&["--norc", "--noprofile", "-c", "true"], Some(&path));

    assert_eq!(out.status.code(), Some(0));
    let rotated = std::fs::read(path.with_extension("jsonl.1")).unwrap();
    assert_eq!(rotated.len(), old.len());
    assert!(rotated.iter().all(|byte| *byte == b'x'));
    assert_eq!(
        std::fs::read_to_string(path.with_extension("jsonl.2")).unwrap(),
        "backup1"
    );
    assert_eq!(
        std::fs::read_to_string(path.with_extension("jsonl.3")).unwrap(),
        "backup2"
    );
    assert!(!path.with_extension("jsonl.4").exists());
    assert_eq!(records(&path).len(), 2);
}

#[test]
fn rotation_failure_keeps_trace_writes_and_exit_outcome() {
    let path = trace_path("rotate-failure");
    let mut old = vec![b'x'; 5 * 1024 * 1024];
    old.push(b'\n');
    std::fs::write(&path, old).unwrap();
    std::fs::write(path.with_extension("jsonl.2"), "older").unwrap();
    std::fs::create_dir(path.with_extension("jsonl.3")).unwrap();

    let out = sill(&["--norc", "--noprofile", "-c", "exit 7"], Some(&path));

    assert_eq!(out.status.code(), Some(7));
    let text = std::fs::read_to_string(&path).unwrap();
    let events: Vec<Value> = text
        .lines()
        .skip(1)
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["event"], "start");
    assert_eq!(events[1]["event"], "exit");
    assert_eq!(events[1]["exit_code"], 7);
}

#[test]
fn records_append_across_runs() {
    let path = trace_path("append");
    sill(&["--norc", "--noprofile", "-c", "exit 1"], Some(&path));
    sill(&["--norc", "--noprofile", "-c", "exit 2"], Some(&path));
    let recs = records(&path);
    let events: Vec<(&str, Option<i64>)> =
        recs.iter().map(|r| (r["event"].as_str().unwrap(), r["exit_code"].as_i64())).collect();
    assert_eq!(events, [("start", None), ("exit", Some(1)), ("start", None), ("exit", Some(2))]);
}
