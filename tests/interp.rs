//! The interpreter (M4): `writ test` runs tests and checks contracts at runtime.

use writ::program::{SourceFile, TestOutcome, run_tests};

/// Runs the tests of `src`; returns (name, "ok" | "skipped" | failure message).
fn run(src: &str, allow_net: bool) -> Vec<(String, String)> {
    let file = SourceFile {
        module: "main".to_string(),
        path: "main.writ".to_string(),
        src: src.to_string(),
    };
    let (reports, results) = run_tests(vec![file], allow_net);
    let Some(results) = results else {
        let codes: Vec<_> = reports[0].diagnostics.iter().map(|d| d.code).collect();
        panic!("tests did not run: {codes:?}");
    };
    results
        .into_iter()
        .map(|r| {
            let outcome = match r.outcome {
                TestOutcome::Passed => "ok".to_string(),
                TestOutcome::Skipped(_) => "skipped".to_string(),
                TestOutcome::Failed { message, .. } => message,
            };
            (r.name, outcome)
        })
        .collect()
}

fn outcome(src: &str) -> String {
    run(src, false).remove(0).1
}

const LIB: &str = "record Account\n    balance: Int where >= 0\n    invariant self.balance < 1_000\nend Account\n\nfn half(n: Int where > 0) -> Int\n    requires n % 2 == 0\n    ensures result * 2 == n\ndo\n    n / 2\nend half\n\nfn wrong(n: Int) -> Int where >= 0\n    ensures result == old(n) + 1\ndo\n    n\nend wrong\n\nrecord Counter\n    n: Int\nend Counter\n\nimpl Counter\n    fn bump(var self) -> Int\n    do\n        self.n = self.n + 1\n        self.n\n    end bump\nend impl\n\nfn reset(var c: Counter) -> Unit\ndo\n    c.n = 0\nend reset\n\n";

fn test(body: &str) -> String {
    let lines: Vec<String> = body.lines().map(|l| format!("    {l}")).collect();
    format!("{LIB}test \"t\" do\n{}\nend test\n", lines.join("\n"))
}

#[test]
fn the_examples_pass() {
    for path in ["examples/bank.writ", "examples/algorithms.writ"] {
        let src = std::fs::read_to_string(path).unwrap();
        for (name, result) in run(&src, false) {
            assert_eq!(result, "ok", "{path}: test {name}");
        }
    }
}

#[test]
fn values_and_mutation() {
    assert_eq!(
        outcome(&test(
            "assert half(4) == 2\nvar c = Counter { n: 5 }\nassert c.bump() == 6\nassert c.n == 6\nreset(c)\nassert c.n == 0"
        )),
        "ok"
    );
    assert_eq!(
        outcome(&test(
            "let xs = [3, 1, 2]\nassert xs.map(fn(x) do x * 10 end fn) == [30, 10, 20]\nassert xs.fold(start: 0, combine: fn(a, x) do a + x end fn) == 6"
        )),
        "ok"
    );
    assert_eq!(
        outcome(&test(
            "assert f\"{half(8)} and {1 + 1}\" == \"4 and 2\"\nassert \"42\".to_int() == Ok(42)\nassert \"x\".to_int().is_err()"
        )),
        "ok"
    );
    assert_eq!(
        outcome(&test(
            "let o: Option<Int> = None\nlet n = match o\ncase Some(v) then\n    v\ncase None then\n    -1\nend match\nassert n == -1"
        )),
        "ok"
    );
}

#[test]
fn contracts_are_checked_at_runtime() {
    assert_eq!(
        outcome(&test("assert half(3) == 1")),
        "`half` requires `n % 2 == 0`, which this call violates"
    );
    assert_eq!(
        outcome(&test("assert half(-2) == -1")),
        "`n` must satisfy `> 0`, but it is -2"
    );
    assert_eq!(
        outcome(&test("assert wrong(1) == 1")),
        "`wrong` promises `result == old(n) + 1`, but the result is 1"
    );
    assert_eq!(
        outcome(&test("assert wrong(-5) == -5")),
        "the result must satisfy `>= 0`, but it is -5"
    );
    assert_eq!(
        outcome(&test("let a = Account { balance: -1 }")),
        "field `balance` of `Account` must satisfy `>= 0`, but it is -1"
    );
    assert_eq!(
        outcome(&test("var a = Account { balance: 10 }\na.balance = 5_000")),
        "invariant of `Account` violated: `self.balance < 1_000` is false for Account { balance: 5000 }"
    );
    assert_eq!(
        outcome(&test("assert 1 + 1 == 3")),
        "assertion failed: 1 + 1 == 3"
    );
    assert_eq!(
        outcome(&test("let x: Int = ?todo\nassert x == 1")),
        "reached the unfilled hole `?todo`"
    );
    assert_eq!(
        outcome(&test("let xs: List<Int> = []\nassert xs.at(0) == 1")),
        "`at` requires `index >= 0 and index < self.len()`, which this call violates"
    );
}

#[test]
fn runaway_tests_are_stopped() {
    let src = "fn deep(n: Int) -> Int\ndo\n    deep(n + 1)\nend deep\n\ntest \"recursion\" do\n    assert deep(0) == 0\nend test\n\ntest \"loop\" do\n    var x = 0\n    while true do\n        x = x + 1\n    end while\nend test\n";
    let results = run(src, false);
    assert_eq!(results[0].1, "recursion too deep");
    assert_eq!(
        results[1].1,
        "step limit exceeded: the test may loop forever"
    );
}

#[test]
fn tests_get_capability_fakes() {
    let src = "use std.sys.Net\nuse std.sys.Clock\n\ntest \"clock\"(clock: Clock) do\n    let c = clock\n    assert true\nend test\n\ntest \"net\"(net: Net) do\n    let n = net\n    assert true\nend test\n";
    assert_eq!(
        run(src, false),
        vec![
            ("clock".to_string(), "ok".to_string()),
            ("net".to_string(), "skipped".to_string())
        ]
    );
    assert_eq!(run(src, true)[1].1, "ok");
}

#[test]
fn tests_do_not_run_on_a_file_with_errors() {
    let file = SourceFile {
        module: "main".to_string(),
        path: "main.writ".to_string(),
        src: "test \"t\" do\n    assert 1 == \"one\"\nend test\n".to_string(),
    };
    let (_, results) = run_tests(vec![file], false);
    assert!(results.is_none());
}

#[test]
fn integers_have_arbitrary_precision() {
    let src = "fn factorial(n: Int where >= 0) -> Int where >= 1\ndo\n    if n == 0 then 1 else n * factorial(n - 1) end if\nend factorial\n\ntest \"big\" do\n    let f = factorial(40)\n    assert f.to_string() == \"815915283247897734345611269596115894272000000000\"\n    assert f / factorial(39) == 40\n    assert f > 170_141_183_460_469_231_731_687_303_715_884_105_727\n    assert -f < 0\n    assert \"-99999999999999999999999999999999999999999\".to_int() == Ok(-99_999_999_999_999_999_999_999_999_999_999_999_999_999)\n    assert f - f + 1 == 1\nend test\n";
    assert_eq!(run(src, false), vec![("big".to_string(), "ok".to_string())]);
}
