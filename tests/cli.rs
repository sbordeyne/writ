//! End-to-end tests of the `writ` binary.

use std::io::Write;
use std::process::{Command, Output, Stdio};

/// Runs `writ <args> -` with `stdin` as the source.
pub fn run(args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_writ"))
        .args(args)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("writ runs");
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(stdin.as_bytes())
        .expect("stdin accepts the source");
    child.wait_with_output().expect("writ exits")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn fmt_refuses_files_with_errors() {
    let out = run(
        &["fmt"],
        "fn f() -> Int\ndo\n    if + then\n        1\n    end if\nend f\n",
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("refusing to format"));
    assert!(out.stdout.is_empty());
}

#[test]
fn fix_reports_skipped_overlapping_fixes() {
    let out = run(&["fix"], "fn f(a: _int) -> Int\ndo\n    1\nend f\n");
    assert!(
        stderr(&out).contains("1 fixes skipped (overlapping)"),
        "{}",
        stderr(&out)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("fn f(a: int)"));
}

#[test]
fn hitting_the_diagnostic_cap_is_reported() {
    let src = format!(
        "fn f() -> Int\ndo\n{}    1\nend f\n",
        "    x;\n".repeat(150)
    );
    let out = run(&["check"], &src);
    assert!(stderr(&out).contains("note: stopped after 100 diagnostics"));
    let out = run(&["check", "--json"], &src);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON output");
    assert_eq!(json["truncated"], true);
    assert_eq!(json["diagnostics"].as_array().map(Vec::len), Some(100));
}
