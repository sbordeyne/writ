//! The review surface (M7): declaration hashes and the semantic diff.

use writ::program::{SourceFile, check};
use writ::review::{Change, declarations, diff};

fn reports(src: &str) -> Vec<writ::FileReport> {
    let file = SourceFile {
        module: "main".to_string(),
        path: "main.writ".to_string(),
        src: src.to_string(),
    };
    check(vec![file])
        .into_iter()
        .filter(|r| !r.is_std)
        .collect()
}

fn changes(old: &str, new: &str) -> Vec<Change> {
    diff(&reports(old), &reports(new))
}

const BASE: &str = "use std.time.Clock\n\nfn clamp(x: Int, hi: Int where >= 0) -> Int where >= 0\n    requires hi < 100\n    intent \"Bound x.\"\ndo\n    let y = if x < 0 then 0 else x end if\n    if y > hi then hi else y end if\nend clamp\n\nrecord Point\n    x: Int\n    invariant self.x >= 0\nend Point\n";

#[test]
fn hashes_ignore_layout_and_local_names() {
    let renamed = BASE
        .replace("let y =", "let z =")
        .replace("y > hi then hi else y", "z > hi then hi else z");
    assert!(changes(BASE, &renamed).is_empty());
    let a = declarations(&reports(BASE)[0]);
    let b = declarations(&reports(&renamed)[0]);
    assert_eq!(a[0].hash, b[0].hash);
    assert_eq!(a[0].hash.len(), 32);
    assert_eq!(a[0].key, "main::clamp");
    assert_eq!(
        a[0].contracts,
        [
            "hi: Int where >= 0",
            "-> Int where >= 0",
            "requires hi < 100"
        ]
    );
}

#[test]
fn the_diff_names_what_changed() {
    let aspects = |new: &str| -> Vec<&'static str> {
        let found = changes(BASE, new);
        assert_eq!(found.len(), 1, "{found:?}");
        found[0].aspects.clone()
    };
    assert_eq!(aspects(&BASE.replace("hi < 100", "hi < 50")), ["contract"]);
    assert_eq!(
        aspects(&BASE.replace("hi: Int where >= 0", "hi: Int where > 0")),
        ["contract"],
        "a refinement is a contract, not a signature change"
    );
    assert_eq!(
        aspects(&BASE.replace("then 0 else x", "then 1 else x")),
        ["body"]
    );
    assert_eq!(
        aspects(&BASE.replace("\"Bound x.\"", "\"Clamp x.\"")),
        ["intent"]
    );
    assert_eq!(
        aspects(&BASE.replace("fn clamp(x: Int,", "fn clamp(clock: Clock, x: Int,")),
        ["signature", "capabilities"]
    );
    assert_eq!(
        aspects(&BASE.replace("self.x >= 0", "self.x > 0")),
        ["contract"]
    );
    assert_eq!(
        aspects(&BASE.replace("fn clamp", "pub fn clamp")),
        ["visibility"]
    );
}

#[test]
fn added_and_removed_declarations() {
    let added = format!("{BASE}\nfn twice(n: Int) -> Int\ndo\n    n * 2\nend twice\n");
    let found = changes(BASE, &added);
    assert_eq!(found.len(), 1);
    assert_eq!(
        (found[0].status, found[0].key.as_str()),
        ("added", "main::twice")
    );
    let found = changes(&added, BASE);
    assert_eq!(
        (found[0].status, found[0].key.as_str()),
        ("removed", "main::twice")
    );
}

#[test]
fn diff_exits_one_on_changes() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_writ"))
        .args(["diff", "examples", "examples"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "no semantic change\n");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_writ"))
        .args([
            "diff",
            "examples/bank.writ",
            "examples/algorithms.writ",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!json["changes"].as_array().unwrap().is_empty());
}

#[test]
fn markdown_for_pull_requests() {
    let found = changes(BASE, &BASE.replace("hi < 100", "hi < 50"));
    let md = writ::review::markdown(&found);
    assert!(
        md.starts_with("### Writ review: 1 declaration changed"),
        "{md}"
    );
    assert!(md.contains("| ✏️ | `main::clamp` | contract |"), "{md}");
    assert!(
        md.contains("```diff\n- contract   requires hi < 100\n+ contract   requires hi < 50\n```"),
        "{md}"
    );
    assert_eq!(
        writ::review::markdown(&[]),
        "**Writ review:** no semantic change.\n"
    );
}

#[test]
fn diff_against_a_git_revision() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_writ"))
        .args(["diff", "--rev", "HEAD", "examples", "--json"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("not a git repository") || stderr.contains("cannot run git") {
        eprintln!("skipped: not in a git checkout");
        return;
    }
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON");
    // The examples are committed: the working tree may only differ by edits in progress.
    assert!(json["changes"].is_array(), "{stderr}");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_writ"))
        .args(["diff", "--rev", "no-such-rev", "examples"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
