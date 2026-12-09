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
fn refinements_inside_type_arguments_and_aliases_are_checked() {
    let lib = "type Small = Int where < 10\n\nfn total(items: List<Int where >= 0>) -> Int\ndo\n    items.fold(start: 0, combine: fn(a, x) do a + x end fn)\nend total\n\nfn first(o: Option<Small>) -> Int\ndo\n    match o\n    case Some(x) then\n        x\n    case None then\n        0\n    end match\nend first\n\nfn small(n: Small) -> Int\ndo\n    n\nend small\n\n";
    let case = |body: &str| outcome(&format!("{lib}test \"t\" do\n    {body}\nend test\n"));
    assert_eq!(case("assert total([1, 2]) == 3"), "ok");
    assert_eq!(
        case("assert total([1, -2]) == -1"),
        "`items` must satisfy `>= 0`, but it is -2"
    );
    assert_eq!(
        case("assert first(Some(12)) == 12"),
        "`o` must satisfy `< 10`, but it is 12"
    );
    assert_eq!(
        case("assert small(10) == 10"),
        "`n` must satisfy `< 10`, but it is 10"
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

fn properties(src: &str, seed: u64) -> Vec<(String, String)> {
    use writ::program::{PropertyOptions, TestKind, TestOptions, run_tests_with};
    let file = SourceFile {
        module: "main".to_string(),
        path: "main.writ".to_string(),
        src: src.to_string(),
    };
    let options = TestOptions {
        allow_net: false,
        verified: false,
        properties: Some(PropertyOptions { cases: 100, seed }),
    };
    let (_, results) = run_tests_with(vec![file], options);
    results
        .expect("no errors")
        .into_iter()
        .filter(|r| r.kind == TestKind::Property)
        .map(|r| {
            let outcome = match r.outcome {
                TestOutcome::Passed => format!("ok {}", r.cases),
                TestOutcome::Skipped(why) => format!("skipped: {why}"),
                TestOutcome::Failed { message, .. } => message,
            };
            (r.name, outcome)
        })
        .collect()
}

const PROPS: &str = "pub fn abs_diff(a: Int, b: Int) -> Int where >= 0\n    intent \"Distance between two integers.\"\ndo\n    a - b\nend abs_diff\n\npub fn safe_div(a: Int, b: Int) -> Int\n    requires b != 0\n    intent \"Division, never by zero.\"\ndo\n    a / b\nend safe_div\n\npub fn inc(n: Int) -> Int\n    ensures result > n\n    intent \"The next integer, supposedly.\"\ndo\n    n\nend inc\n\npub fn head(items: List<Int>) -> Int\n    intent \"The first item.\"\ndo\n    items.at(0)\nend head\n\npub fn ident<T>(x: T) -> T\n    intent \"Identity.\"\ndo\n    x\nend ident\n\nrecord Point\n    x: Int where >= 0\n    y: Int\nend Point\n\npub fn norm(p: Point) -> Int where >= 0\n    intent \"Manhattan norm.\"\ndo\n    p.x + p.y\nend norm\n";

#[test]
fn properties_find_and_shrink_counterexamples() {
    let results = properties(PROPS, 7);
    let get = |name: &str| {
        results
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, o)| o.clone())
            .unwrap()
    };
    assert_eq!(
        get("abs_diff"),
        "the result must satisfy `>= 0`, but it is -1 (with a: 0, b: 1)"
    );
    assert_eq!(get("safe_div"), "ok 100");
    assert_eq!(
        get("inc"),
        "`inc` promises `result > n`, but the result is 0 (with n: 0)"
    );
    assert_eq!(
        get("head"),
        "`at` requires `index >= 0 and index < self.len()`, which this call violates (with items: [])"
    );
    assert_eq!(get("ident"), "ok 100");
    assert_eq!(
        get("norm"),
        "the result must satisfy `>= 0`, but it is -1 (with p: Point { x: 0, y: -1 })"
    );
    assert_eq!(
        properties(PROPS, 7),
        results,
        "a seed reproduces the same run"
    );
}

#[test]
fn properties_skip_functions_without_valid_inputs() {
    let src = "pub fn never(n: Int) -> Int\n    requires n > n\n    intent \"Unreachable.\"\ndo\n    n\nend never\n";
    assert_eq!(
        properties(src, 1)[0].1,
        "skipped: no generated input satisfied the preconditions in 5000 tries"
    );
}

#[test]
fn loop_invariants_are_checked_at_runtime() {
    let src = "fn f(n: Int) -> Int\ndo\n    var i = 0\n    while i < n\n        invariant i < 3\n    do\n        i = i + 1\n    end while\n    i\nend f\n\ntest \"small\" do\n    assert f(2) == 2\nend test\n\ntest \"big\" do\n    assert f(5) == 5\nend test\n\ntest \"entry\" do\n    var j = 5\n    for k in 0..2\n        invariant j < 5\n    do\n        j = j + k\n    end for\nend test\n";
    let results = run(src, false);
    assert_eq!(results[0].1, "ok");
    assert_eq!(
        results[1].1,
        "loop invariant `i < 3` does not hold after an iteration"
    );
    assert_eq!(
        results[2].1,
        "loop invariant `j < 5` does not hold on entry"
    );
}

#[test]
fn clock_and_random_fakes_are_deterministic() {
    let src = "use std.sys.Clock\nuse std.sys.Random\n\nfn elapsed(clock: Clock) -> Int\ndo\n    let start = clock.now()\n    clock.now() - start\nend elapsed\n\ntest \"clock\"(clock: Clock) do\n    assert clock.now() == 1_704_067_200_001\n    assert elapsed(clock) == 1\nend test\n\ntest \"random\"(random: Random) do\n    let a = random.int(low: 0, high: 10)\n    let b = random.int(low: 0, high: 10)\n    assert a >= 0 and a < 10 and b >= 0 and b < 10\nend test\n\ntest \"bad range\"(random: Random) do\n    let x = random.int(low: 5, high: 5)\nend test\n";
    let results = run(src, false);
    assert_eq!(results[0].1, "ok");
    assert_eq!(results[1].1, "ok");
    assert_eq!(
        results[2].1,
        "`int` requires `low < high`, which this call violates"
    );
    assert_eq!(run(src, false), results, "same results every run");
}

#[test]
fn file_database_and_network_fakes() {
    let src = std::fs::read_to_string("tests/fixtures/io.writ").unwrap();
    let results = run(&src, true);
    assert_eq!(results.len(), 3);
    for (name, result) in results {
        assert_eq!(result, "ok", "test {name}");
    }
    let skipped = run(&src, false);
    assert_eq!(skipped[2], ("network".to_string(), "skipped".to_string()));
}

#[test]
fn a_range_loop_variable_is_the_next_position_in_invariants() {
    let src = "fn twice(n: Int where >= 0) -> Int\ndo\n    var total = 0\n    for i in 0..n\n        invariant total == 2 * i\n    do\n        total = total + 2\n    end for\n    total\nend twice\n\nfn wrong(n: Int where >= 0) -> Int\ndo\n    var total = 0\n    for i in 0..n\n        invariant total == i + 1\n    do\n        total = total + 1\n    end for\n    total\nend wrong\n\ntest \"right\" do\n    assert twice(3) == 6\nend test\n\ntest \"wrong\" do\n    assert wrong(3) == 3\nend test\n";
    let results = run(src, false);
    assert_eq!(results[0].1, "ok");
    assert_eq!(
        results[1].1,
        "loop invariant `total == i + 1` does not hold on entry"
    );
}
