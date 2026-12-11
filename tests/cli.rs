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

fn writ(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_writ"))
        .args(args)
        .output()
        .expect("writ runs")
}

const UNUSED_IMPORT: &str = "use std.collections.Map\n\nfn f() -> Int\ndo\n    1\nend f\n";

#[test]
fn warnings_fail_only_when_denied() {
    let out = run(&["check"], UNUSED_IMPORT);
    assert_eq!(out.status.code(), Some(0));
    assert!(stderr(&out).contains("warning[W0200]: unused import `Map`"));
    assert!(stderr(&out).contains("1 warning"));
    let out = run(&["check", "--deny-warnings"], UNUSED_IMPORT);
    assert_eq!(out.status.code(), Some(1));
    let out = run(&["check", "--json", "--deny-warnings"], UNUSED_IMPORT);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], false);
    assert_eq!(json["diagnostics"][0]["severity"], "warning");
}

#[test]
fn fix_removes_unused_imports_and_renames_typos() {
    let src = "use std.collections.Map\n\nfn f(account: Int) -> Int\ndo\n    acount\nend f\n";
    let out = run(&["fix"], src);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let fixed = String::from_utf8_lossy(&out.stdout);
    assert!(!fixed.contains("use std.collections.Map"), "{fixed}");
    assert!(fixed.contains("    account\n"), "{fixed}");
}

#[test]
fn check_a_directory_of_modules() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("modules");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("bank")).unwrap();
    std::fs::write(
        root.join("bank/accounts.writ"),
        "pub record Account\n    intent \"An account.\"\n    balance: Int\nend Account\n",
    )
    .unwrap();
    std::fs::write(
        root.join("main.writ"),
        "use bank.accounts.Account\n\nfn f(a: Account) -> Account\ndo\n    a\nend f\n",
    )
    .unwrap();
    let out = writ(&["check", root.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    std::fs::write(root.join("main.writ"), "use bank.accounts.Acount\n").unwrap();
    let out = writ(&["check", "--json", root.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], false);
    let main = json["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["file"].as_str().unwrap().ends_with("main.writ"))
        .unwrap();
    assert_eq!(main["diagnostics"][0]["code"], "E0200");
    assert_eq!(
        main["diagnostics"][0]["fix"]["edits"][0]["replacement"],
        "Account"
    );
    let main_path = root.join("main.writ");
    let out = writ(&["check", main_path.to_str().unwrap()]);
    assert!(
        stderr(&out).contains("E0204"),
        "without --root, siblings are unknown"
    );
    let root_arg = root.to_str().unwrap();
    let out = writ(&["fix", main_path.to_str().unwrap(), "--root", root_arg]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("use bank.accounts.Account\n"));
    let out = writ(&[
        "check",
        "--root",
        "/nonexistent-root",
        main_path.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn parse_json_carries_the_resolution() {
    let out = run(
        &["parse", "--json"],
        "fn f(x: Int) -> Int\ndo\n    x\nend f\n",
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let resolution = &json["resolution"];
    assert_eq!(resolution["module"], "main");
    assert_eq!(resolution["defs"][0]["id"], "main::f");
    let param = &resolution["locals"][0];
    assert_eq!(
        (param["name"].as_str(), param["kind"].as_str()),
        (Some("x"), Some("param"))
    );
    let targets: Vec<_> = resolution["references"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["target"].as_str().unwrap().to_string())
        .collect();
    assert!(targets.contains(&"std.prelude::Int".to_string()));
    assert!(targets.contains(&param["id"].as_str().unwrap().to_string()));
    assert!(json["ast"].is_object());
}

#[test]
fn holes_lists_expected_types() {
    let src = "fn f(a: Int) -> Int\ndo\n    ?todo\nend f\n";
    let out = run(&["holes"], src);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "-:3:5 ?todo: Int  (in scope: a)\n"
    );
    let out = run(&["holes", "--json"], src);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["holes"][0]["expected"], "Int");
    assert_eq!(json["holes"][0]["candidates"][0], "a");
}

#[test]
fn caps_command() {
    let src = "use std.time.Clock\n\nfn now(clock: Clock) -> Int\ndo\n    let c = clock\n    1\nend now\n\nfn pure() -> Int\ndo\n    1\nend pure\n";
    let out = run(&["caps"], src);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "now: clock: Clock\npure: pure\n"
    );
    let out = run(&["caps", "--json"], src);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["functions"][0]["capabilities"][0]["type"], "Clock");
}

#[test]
fn test_command_reports_failures() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("testcmd");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("t.writ");
    std::fs::write(&file, "test \"good\" do\n    assert 1 + 1 == 2\nend test\n\ntest \"bad\" do\n    assert 1 + 1 == 3\nend test\n").unwrap();
    let out = writ(&["test", file.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("test \"good\" ... ok\ntest \"bad\" ... FAILED\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("t.writ:6:12: assertion failed: 1 + 1 == 3"),
        "{stdout}"
    );
    assert!(stdout.ends_with("1 passed, 1 failed, 0 skipped\n"));
    let out = writ(&["test", "--json", file.to_str().unwrap()]);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["failed"], 1);
    assert_eq!(json["tests"][1]["at"]["line"], 6);
}

#[test]
fn test_command_runs_properties() {
    let out = writ(&["test", "examples", "--properties", "--cases", "20"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("property `gcd` ... ok (20 cases)"),
        "{stdout}"
    );
    assert!(stdout.contains("property `map` ... skipped: cannot generate a `fn(T) -> U`"));
}

/// Runs `writ query <path> <args>` and parses its JSON output.
fn query(path: &str, args: &[&str]) -> serde_json::Value {
    let out = Command::new(env!("CARGO_BIN_EXE_writ"))
        .args(["query", path])
        .args(args)
        .arg("--json")
        .output()
        .expect("writ runs");
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    serde_json::from_slice(&out.stdout).expect("JSON output")
}

#[test]
fn query_answers_what_is_at_a_position() {
    let found = query("examples/bank.writ", &["at", "--at", "45:20"]);
    assert_eq!(found["type"], "Bool");
    assert_eq!(found["expression"], "account.frozen");
    assert_eq!(found["target"], "bank::Account::frozen");
    assert_eq!(found["definition"]["line"], 16);
    let local = query("examples/bank.writ", &["at", "--at", "53:20"]);
    assert_eq!(local["name"], "account");
    assert_eq!(local["type"], "Account");
    assert_eq!(local["definition"]["line"], 44);
}

#[test]
fn query_finds_uses_callers_and_match_sites() {
    let refs = query("examples/bank.writ", &["refs", "--name", "Ledger.find"]);
    let target = &refs["targets"][0];
    assert_eq!(target["target"], "bank::Ledger::find");
    let within: Vec<&str> = target["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["within"].as_str().unwrap())
        .collect();
    assert_eq!(within, ["Ledger", "withdraw", "withdraw", "withdraw"]);

    let callers = query("examples", &["callers", "--name", "withdraw"]);
    let results = &callers["targets"][0]["results"];
    assert_eq!(results.as_array().unwrap().len(), 1);
    assert_eq!(results[0]["within"], "test \"withdraw refuses overdrafts\"");

    let matches = query(
        "examples/bank.writ",
        &["matches", "--name", "WithdrawError"],
    );
    let site = &matches["targets"][0]["results"][0];
    assert_eq!(site["within"], "describe");
    assert_eq!(site["catch_all"], false);
    assert_eq!(site["variants"].as_array().unwrap().len(), 4);
}

#[test]
fn query_reports_bad_requests() {
    let out = Command::new(env!("CARGO_BIN_EXE_writ"))
        .args(["query", "examples/bank.writ", "refs", "--name", "Nope"])
        .output()
        .expect("writ runs");
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("no definition named `Nope`"));
    let out = Command::new(env!("CARGO_BIN_EXE_writ"))
        .args(["query", "examples", "at", "--at", "1:1"])
        .output()
        .expect("writ runs");
    assert!(stderr(&out).contains("`--at` needs a file"));
}

#[test]
fn unknown_flags_are_refused() {
    let out = run(&["check", "--jsno"], "fn f() -> Int\ndo\n    1\nend f\n");
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).contains("unknown flag `--jsno`"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn doc_renders_the_public_surface_as_markdown() {
    let out = Command::new(env!("CARGO_BIN_EXE_writ"))
        .args(["doc", "examples/bank.writ"])
        .output()
        .expect("writ runs");
    assert!(out.status.success(), "{}", stderr(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("# `bank`"), "{text}");
    assert!(text.contains("## `withdraw` (fn)"), "{text}");
    assert!(
        text.contains("* `requires ledger.find(acct).is_some()`"),
        "{text}"
    );
    assert!(text.contains("**Capabilities:**"), "{text}");
}
