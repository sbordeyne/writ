//! Static verification (M5): obligations are translated to SMT-LIB. The
//! solving tests run only when an SMT solver (`z3`, or `$WRIT_SMT`) is found.

use writ::program::{FileObligations, SourceFile, verify};
use writ::verify::{Obligation, Status, solve, solver};

fn obligations(src: &str) -> Vec<Obligation> {
    let file = SourceFile {
        module: "main".to_string(),
        path: "main.writ".to_string(),
        src: src.to_string(),
    };
    let (_, files) = verify(vec![file]);
    let mut files: Vec<FileObligations> = files.expect("no errors");
    files.remove(0).obligations
}

fn summary(obs: &[Obligation]) -> Vec<String> {
    obs.iter()
        .map(|o| format!("{} {}: {}", o.function, o.kind, o.text))
        .collect()
}

const ABS: &str = "fn abs(x: Int) -> Int where >= 0\n    ensures result == x or result == -x\ndo\n    if x < 0 then -x else x end if\nend abs\n\nfn bad_abs(x: Int) -> Int where >= 0\ndo\n    x\nend bad_abs\n\nfn half(n: Int where >= 0) -> Int\n    requires n % 2 == 0\n    ensures result * 2 == n\ndo\n    n / 2\nend half\n\nfn quarter(n: Int where >= 0) -> Int\n    requires n % 4 == 0\ndo\n    half(half(n))\nend quarter\n\nfn careless(n: Int) -> Int\ndo\n    half(n)\nend careless\n";

#[test]
fn obligations_are_collected() {
    let obs = obligations(ABS);
    assert_eq!(
        summary(&obs),
        vec![
            "abs result refinement: Int where >= 0",
            "abs ensures: result == x or result == -x",
            "bad_abs result refinement: Int where >= 0",
            "half ensures: result * 2 == n",
            "half nonzero divisor: n % 2",
            "half nonzero divisor: n / 2",
            "quarter nonzero divisor: n % 4",
            "quarter precondition of half: n % 2 == 0",
            "quarter precondition of half: n % 2 == 0",
            "careless precondition of half: n % 2 == 0",
        ]
    );
    let abs = &obs[0].smt;
    assert!(abs.contains("(declare-const v_x Int)"), "{abs}");
    assert!(
        abs.contains("(define-fun result () Int (ite (< v_x 0) (- v_x) v_x))"),
        "{abs}"
    );
    assert!(abs.contains("(assert (not (>= result 0)))"), "{abs}");
    assert!(
        obs[3].smt.contains("(div (abs v_n) (abs 2))"),
        "truncating division"
    );
    assert!(obs.iter().all(|o| o.status == Status::Pending));
}

#[test]
fn unsupported_functions_say_why() {
    let src = std::fs::read_to_string("examples/algorithms.writ").unwrap();
    let obs = obligations(&src);
    assert!(
        obs.iter().all(|o| o.status == Status::Pending),
        "every example is supported"
    );
    let floats = obligations(
        "fn rest(x: Float) -> Float\n    ensures result < x\ndo\n    x % 2.0\nend rest\n",
    );
    assert_eq!(
        floats[0].status,
        Status::Unsupported {
            reason: "`%` on floats".to_string()
        }
    );
    for name in [
        "gcd",
        "fibonacci",
        "collatz_steps",
        "binary_search",
        "parse_port",
    ] {
        assert!(
            obs.iter()
                .filter(|o| o.function == name)
                .all(|o| o.status == Status::Pending),
            "{name}"
        );
    }
}

#[test]
fn the_solver_proves_and_refutes() {
    let Some(solver) = solver() else {
        eprintln!("skipped: no SMT solver installed");
        return;
    };
    let mut obs = obligations(ABS);
    solve(&mut obs, &solver);
    let status: Vec<String> = obs
        .iter()
        .map(|o| match &o.status {
            Status::Proved => "proved".to_string(),
            Status::Failed { counterexample } => format!("failed {counterexample:?}"),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(status[0], "proved");
    assert_eq!(status[1], "proved");
    assert!(status[2].starts_with("failed [(\"x\", \"-"), "{status:?}");
    for s in &status[3..9] {
        assert_eq!(s, "proved", "{status:?}");
    }
    assert!(status[9].starts_with("failed"), "{status:?}");
    let src = std::fs::read_to_string("examples/algorithms.writ").unwrap();
    let mut obs = obligations(&src);
    solve(&mut obs, &solver);
    for o in obs.iter().filter(|o| o.function == "gcd") {
        assert_eq!(o.status, Status::Proved, "{} {}", o.kind, o.text);
    }
}

#[test]
fn proved_obligations_skip_their_runtime_checks() {
    use writ::program::{TestOptions, TestOutcome, run_tests_with};
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = format!(
        "{ABS}\ntest \"abs\" do\n    assert abs(-3) == 3\nend test\n\ntest \"bad\" do\n    assert bad_abs(-3) == 3\nend test\n"
    );
    let file = SourceFile {
        module: "main".to_string(),
        path: "main.writ".to_string(),
        src,
    };
    let options = TestOptions {
        verified: true,
        ..TestOptions::default()
    };
    let (_, run) = run_tests_with(vec![file], options);
    let run = run.expect("no errors");
    assert_eq!(
        run.proved, 8,
        "abs (2), half (3), quarter (3); bad_abs and careless are refuted"
    );
    assert_eq!(run.skipped_checks, 2, "abs's result refinement and ensures");
    let texts: Vec<(&str, usize)> = run
        .skipped
        .iter()
        .map(|c| (c.text.as_str(), c.count))
        .collect();
    assert_eq!(
        texts,
        [("Int where >= 0", 1), ("result == x or result == -x", 1)],
        "each skipped check names its obligation"
    );
    assert_eq!(run.skipped[0].line, 1);
    assert!(matches!(run.results[0].outcome, TestOutcome::Passed));
    let TestOutcome::Failed { message, .. } = &run.results[1].outcome else {
        panic!("bad_abs's unproved refinement still runs");
    };
    assert_eq!(message, "the result must satisfy `>= 0`, but it is -3");
}

/// Solves the obligations of `src`: (function, kind, "proved" | "failed" | other).
fn solved(src: &str) -> Vec<(String, String, String)> {
    let Some(solver) = solver() else {
        return Vec::new();
    };
    let mut obs = obligations(src);
    solve(&mut obs, &solver);
    obs.into_iter()
        .map(|o| {
            let status = match o.status {
                Status::Proved => "proved".to_string(),
                Status::Failed { .. } => "failed".to_string(),
                other => format!("{other:?}"),
            };
            (o.function, o.kind, status)
        })
        .collect()
}

#[test]
fn loops_are_verified_with_their_invariants() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let sum = "fn sum_to(n: Int where >= 0) -> Int where >= 0\n    ensures result >= n\ndo\n    var total = 0\n    var i = 0\n    while i < n\n        invariant total >= i and i <= n and i >= 0\n    do\n        i = i + 1\n        total = total + i\n    end while\n    total\nend sum_to\n";
    assert!(
        solved(sum).iter().all(|(_, _, s)| s == "proved"),
        "{:?}",
        solved(sum)
    );
    let weak = sum.replace("        invariant total >= i and i <= n and i >= 0\n", "");
    let results = solved(&weak);
    assert!(
        results.contains(&(
            "sum_to".to_string(),
            "ensures".to_string(),
            "failed".to_string()
        )),
        "{results:?}"
    );
    let wrong = sum.replace(
        "invariant total >= i and i <= n and i >= 0",
        "invariant total > i",
    );
    let results = solved(&wrong);
    assert!(
        results.contains(&(
            "sum_to".to_string(),
            "loop invariant on entry".to_string(),
            "failed".to_string()
        )),
        "{results:?}"
    );
    let for_loop = "fn count(n: Int where >= 0) -> Int\n    ensures result == n\ndo\n    var c = 0\n    for i in 0..n\n        invariant c >= 0\n    do\n        c = c + 1\n    end for\n    c\nend count\n";
    let results = solved(for_loop);
    assert!(
        results.contains(&(
            "count".to_string(),
            "ensures".to_string(),
            "failed".to_string()
        )),
        "the invariant is too weak to prove `result == n`: {results:?}"
    );
}

#[test]
fn early_returns_branches_and_asserts() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = "fn clamp(x: Int, lo: Int, hi: Int) -> Int\n    requires lo <= hi\n    ensures result >= lo and result <= hi\ndo\n    if x < lo then\n        return lo\n    end if\n    var y = x\n    if y > hi then\n        y = hi\n    end if\n    assert y >= lo\n    y\nend clamp\n\nfn sign(n: Int) -> Int where -1..2\ndo\n    match n\n    case 0 then\n        0\n    case m if m > 0 then\n        1\n    case _ then\n        -1\n    end match\nend sign\n";
    let results = solved(src);
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(results.iter().all(|(_, _, s)| s == "proved"), "{results:?}");
}

#[test]
fn records_and_enums_are_verified() {
    let Some(solver) = solver() else {
        eprintln!("skipped: no SMT solver installed");
        return;
    };
    let src = std::fs::read_to_string("tests/fixtures/records.writ").unwrap();
    let mut obs = obligations(&src);
    solve(&mut obs, &solver);
    let status = |function: &str, kind: &str| {
        let o = obs
            .iter()
            .find(|o| o.function == function && o.kind == kind)
            .expect("obligation");
        match &o.status {
            Status::Proved => "proved".to_string(),
            Status::Failed { counterexample } => {
                let values: Vec<String> = counterexample
                    .iter()
                    .map(|(n, v)| format!("{n} = {v}"))
                    .collect();
                values.join(", ")
            }
            other => format!("{other:?}"),
        }
    };
    assert_eq!(status("deposit", "ensures"), "proved");
    assert_eq!(status("deposit", "record invariants"), "proved");
    assert_eq!(status("open", "record invariants"), "proved");
    assert_eq!(status("area", "result refinement"), "proved");
    assert!(
        status("bad_withdraw", "record invariants").contains("a = Account { balance: 0, limit: ")
    );
    assert_eq!(status("bad_area", "result refinement"), "s = Circle(-1)");
}

#[test]
fn results_are_cached_by_obligation() {
    use writ::verify::solve_cached;
    let Some(solver) = solver() else {
        eprintln!("skipped: no SMT solver installed");
        return;
    };
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("verify-cache");
    let _ = std::fs::remove_dir_all(&dir);
    let mut first = obligations(ABS);
    let distinct: std::collections::HashSet<&str> = first.iter().map(|o| o.smt.as_str()).collect();
    let repeated = first.len() - distinct.len();
    assert_eq!(
        solve_cached(&mut first, &solver, Some(&dir)),
        repeated,
        "an identical script is solved once"
    );
    let mut again = obligations(ABS);
    assert_eq!(
        solve_cached(&mut again, &solver, Some(&dir)),
        first.len(),
        "every result is reused"
    );
    assert_eq!(
        first.iter().map(|o| &o.status).collect::<Vec<_>>(),
        again.iter().map(|o| &o.status).collect::<Vec<_>>()
    );
    let edited = ABS.replace(
        "    if x < 0 then -x else x end if",
        "    if x <= 0 then -x else x end if",
    );
    let mut changed = obligations(&edited);
    let hits = solve_cached(&mut changed, &solver, Some(&dir));
    assert_eq!(
        hits,
        first.len() - 2,
        "only abs's two obligations are solved again"
    );
}

/// The status of each obligation of `src`, as "proved" or the counterexample.
fn statuses(src: &str) -> Vec<(String, String, String)> {
    let Some(solver) = solver() else {
        return Vec::new();
    };
    let mut obs = obligations(src);
    solve(&mut obs, &solver);
    obs.into_iter()
        .map(|o| {
            let status = match o.status {
                Status::Proved => "proved".to_string(),
                Status::Failed { counterexample } => {
                    let values: Vec<String> = counterexample
                        .iter()
                        .map(|(n, v)| format!("{n} = {v}"))
                        .collect();
                    format!("failed: {}", values.join(", "))
                }
                other => format!("{other:?}"),
            };
            (o.function, o.kind, status)
        })
        .collect()
}

#[test]
fn binary_search_is_proved_and_its_mutants_are_not() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = std::fs::read_to_string("examples/algorithms.writ").unwrap();
    let search: Vec<_> = statuses(&src)
        .into_iter()
        .filter(|(f, _, _)| f == "binary_search")
        .collect();
    assert_eq!(search.len(), 12, "{search:?}");
    assert!(search.iter().all(|(_, _, s)| s == "proved"), "{search:?}");

    let unbounded = src.replace(" and hi <= items.len()", "");
    let results = statuses(&unbounded);
    let at = results
        .iter()
        .find(|(f, k, _)| f == "binary_search" && k == "precondition of at")
        .unwrap();
    assert!(at.2.starts_with("failed: items = ["), "{at:?}");

    let wrong = src.replace("return Some(mid)", "return Some(lo)");
    let results = statuses(&wrong);
    assert!(
        results.iter().any(|(f, k, s)| f == "binary_search"
            && k == "ensures (return in a loop)"
            && s.starts_with("failed")),
        "{results:?}"
    );
}

#[test]
fn var_parameters_methods_and_lists_are_verified() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = std::fs::read_to_string("tests/fixtures/generics.writ").unwrap();
    let results = statuses(&src);
    assert_eq!(results.len(), 17, "{results:?}");
    for (function, kind, status) in &results {
        if function == "bad_bump" && kind == "record invariants" {
            assert!(
                status.starts_with("failed: by = ") && status.contains("c = Counter { value: "),
                "{status}"
            );
        } else {
            assert_eq!(status, "proved", "{function} {kind}");
        }
    }
    let smt = obligations(&src);
    let first = smt.iter().find(|o| o.function == "first_or_zero").unwrap();
    assert!(
        first.smt.contains("(declare-datatypes ((D_Option_Int 0))"),
        "{}",
        first.smt
    );
}

#[test]
fn the_bank_withdrawal_is_proved_through_its_interface() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = std::fs::read_to_string("examples/bank.writ").unwrap();
    let withdraw: Vec<_> = statuses(&src)
        .into_iter()
        .filter(|(f, _, _)| f == "withdraw")
        .collect();
    assert!(withdraw.len() >= 2, "{withdraw:?}");
    assert!(
        withdraw.iter().all(|(_, _, s)| s == "proved"),
        "{withdraw:?}"
    );
    let smt = obligations(&src);
    let ensures = smt
        .iter()
        .find(|o| o.function == "withdraw" && o.kind == "ensures")
        .unwrap();
    assert!(
        ensures.smt.contains("(declare-sort I_Ledger 0)"),
        "{}",
        ensures.smt
    );
    assert!(
        ensures
            .smt
            .contains("(declare-fun |main::Ledger.find(I_Ledger,Int)|")
    );

    let off_by_one = src.replace("Ok(updated.balance)", "Ok(updated.balance + 1)");
    let results = statuses(&off_by_one);
    assert!(
        results
            .iter()
            .any(|(f, k, s)| f == "withdraw" && k == "ensures" && s.starts_with("failed")),
        "{results:?}"
    );
}

#[test]
fn strings_and_the_try_operator_are_verified() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = "fn greet(name: String) -> String\n    ensures result.len() > 6\ndo\n    f\"Hello {name}\"\nend greet\n\nfn label(n: Int) -> String\n    ensures n < 0 => result.len() >= 2\ndo\n    \"#\" + n.to_string()\nend label\n\nfn quoted(s: String) -> String\n    requires s != \"say \\\"hi\\\"\"\n    ensures result != \"say \\\"hi\\\"\"\ndo\n    s\nend quoted\n\nfn bad_quoted(s: String) -> String\n    ensures result != \"say \\\"hi\\\"\"\ndo\n    s\nend bad_quoted\n";
    let results = statuses(src);
    assert_eq!(
        results,
        vec![
            (
                "greet".to_string(),
                "ensures".to_string(),
                "failed: name = \"\"".to_string()
            ),
            (
                "label".to_string(),
                "ensures".to_string(),
                "proved".to_string()
            ),
            (
                "quoted".to_string(),
                "ensures".to_string(),
                "proved".to_string()
            ),
            (
                "bad_quoted".to_string(),
                "ensures".to_string(),
                "failed: s = \"say \\\"hi\\\"\"".to_string()
            ),
        ]
    );
    let algorithms = std::fs::read_to_string("examples/algorithms.writ").unwrap();
    let port: Vec<_> = statuses(&algorithms)
        .into_iter()
        .filter(|(f, _, _)| f == "parse_port")
        .collect();
    assert!(
        !port.is_empty() && port.iter().all(|(_, _, s)| s == "proved"),
        "{port:?}"
    );
}

#[test]
fn var_self_methods_are_verified() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = std::fs::read_to_string("tests/fixtures/methods.writ").unwrap();
    let results = statuses(&src);
    assert_eq!(results.len(), 9, "{results:?}");
    for (function, kind, status) in &results {
        if function == "bad" && kind == "ensures" {
            assert!(
                status.starts_with("failed: self = Counter { value: "),
                "{status}"
            );
        } else {
            assert_eq!(status, "proved", "{function} {kind}");
        }
    }
}

#[test]
fn break_and_continue_are_verified() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = std::fs::read_to_string("tests/fixtures/jumps.writ").unwrap();
    let results = statuses(&src);
    assert_eq!(results.len(), 19, "{results:?}");
    for (function, kind, status) in &results {
        if function == "bad_continue" && kind == "loop invariant preserved" {
            assert!(status.starts_with("failed: items = ["), "{status}");
        } else {
            assert_eq!(status, "proved", "{function} {kind}");
        }
    }
    let leaky = src.replace(
        "            break\n        end if\n        i = i + 1\n    end while\n    i\n",
        "            break\n        end if\n        i = i + 1\n    end while\n    i + 1\n",
    );
    assert!(
        statuses(&leaky)
            .iter()
            .any(|(f, k, s)| f == "after_break" && k == "ensures" && s.starts_with("failed")),
        "the state after the loop is the state at the break"
    );
}

#[test]
fn generic_functions_and_function_values_are_verified() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = std::fs::read_to_string("tests/fixtures/generic.writ").unwrap();
    for (function, kind, status) in statuses(&src) {
        if function == "bad_squares" {
            assert_ne!(status, "proved", "{function} {kind}");
        } else {
            assert_eq!(status, "proved", "{function} {kind}");
        }
    }
    let smt = obligations(&src);
    let map = smt.iter().find(|o| o.function == "map").unwrap();
    assert!(map.smt.contains("(declare-sort P_T 0)"), "{}", map.smt);
    assert!(map.smt.contains("(Array P_T P_U)"), "{}", map.smt);
    let plus = smt.iter().find(|o| o.function == "plus_two").unwrap();
    assert!(plus.smt.contains("(lambda ((x_"), "{}", plus.smt);
}

#[test]
fn range_invariants_name_the_next_position() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = "fn count(n: Int where >= 0) -> Int\n    ensures result == n\ndo\n    var c = 0\n    for i in 0..n\n        invariant c == i\n    do\n        c = c + 1\n    end for\n    c\nend count\n";
    let results = statuses(src);
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(results.iter().all(|(_, _, s)| s == "proved"), "{results:?}");
    let off = src.replace("invariant c == i", "invariant c == i + 1");
    assert!(
        statuses(&off)
            .iter()
            .any(|(_, k, s)| k == "loop invariant on entry" && s.starts_with("failed")),
        "on entry, `i` is the range's start"
    );
}

#[test]
fn floats_follow_ieee_754() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = std::fs::read_to_string("tests/fixtures/floats.writ").unwrap();
    let results = statuses(&src);
    for (function, kind, status) in &results {
        if function == "average" {
            // Overflow to infinity (or NaN) breaks the naive midpoint.
            assert!(status.starts_with("failed: a = "), "{status}");
        } else {
            assert_eq!(status, "proved", "{function} {kind}");
        }
    }
    assert_eq!(results.len(), 4);
    let smt = &obligations(&src)[0].smt;
    assert!(
        smt.contains("(fp.div RNE v_x (fp #b0 #b10000000000 #b"),
        "{smt}"
    );
}

#[test]
fn capability_calls_are_verified_but_never_assumed_equal() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = std::fs::read_to_string("tests/fixtures/capabilities.writ").unwrap();
    for (function, kind, status) in statuses(&src) {
        if function == "same_twice" && kind == "ensures" {
            assert_eq!(
                status, "failed: random = <Random #0>",
                "two draws can differ"
            );
        } else {
            assert_eq!(status, "proved", "{function} {kind}");
        }
    }
}

#[test]
fn refuted_contracts_are_warnings_with_a_counterexample() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_writ"))
        .args(["check", "tests/fixtures/floats.writ", "--verify", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "a warning does not fail the check"
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let diagnostics = json["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0]["code"], "W0500");
    let message = diagnostics[0]["message"].as_str().unwrap();
    assert!(
        message.starts_with(
            "`average` ensures `result >= a or result >= b` can fail, for example with a = "
        ),
        "{message}"
    );
}

#[test]
fn integer_division_needs_a_nonzero_divisor() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = "fn ratio(a: Int, b: Int) -> Int\ndo\n    a / b\nend ratio\n\nfn safe(a: Int, b: Int) -> Int\ndo\n    if b == 0 then 0 else a % b end if\nend safe\n";
    let results = statuses(src);
    assert_eq!(results.len(), 2, "{results:?}");
    assert_eq!(results[0].1, "nonzero divisor");
    assert!(results[0].2.ends_with("b = 0"), "{results:?}");
    assert_eq!(results[1].2, "proved");
}

#[test]
fn a_goal_cannot_use_facts_established_after_it() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    // An `assert` is a fact for what follows it, not for itself.
    let assert = "fn f(x: Int) -> Int\ndo\n    assert x > 0\n    x\nend f\n";
    assert_eq!(statuses(assert)[0].2, "failed: x = 0");
    // The invariants hold after the loop only because they hold on entry.
    let entry = "fn g(b: Int) -> Int\ndo\n    var s = 0\n    for i in 0..3\n        invariant b < 3\n    do\n        s = s + 1\n    end for\n    s\nend g\n";
    let results = statuses(entry);
    let on_entry = results
        .iter()
        .find(|(_, k, _)| k == "loop invariant on entry")
        .unwrap();
    assert!(on_entry.2.starts_with("failed: b = "), "{results:?}");
}

#[test]
fn lambdas_with_lets_and_calls() {
    if solver().is_none() {
        eprintln!("skipped: no SMT solver installed");
        return;
    }
    let src = std::fs::read_to_string("tests/fixtures/lambdas.writ").unwrap();
    for (function, kind, status) in statuses(&src) {
        if function == "halves" {
            assert!(
                status.starts_with("failed"),
                "`half` must accept every argument"
            );
        } else {
            assert_eq!(status, "proved", "{function} {kind}");
        }
    }
    let smt = obligations(&src);
    let positive = smt.iter().find(|o| o.function == "positive").unwrap();
    assert!(positive.smt.contains("(forall ((x_"), "{}", positive.smt);
}

#[test]
fn termination_measures_are_proved_or_refuted() {
    let Some(solver) = solver() else {
        return;
    };
    let src = std::fs::read_to_string("tests/fixtures/compiled_decreases.writ").unwrap();
    let mut obs = obligations(&src);
    solve(&mut obs, &solver);
    let status = |function: &str, kind: &str| {
        obs.iter()
            .filter(|o| o.function == function && o.kind == kind)
            .map(|o| matches!(o.status, Status::Proved))
            .collect::<Vec<_>>()
    };
    assert_eq!(status("gcd", "measure not negative"), [true]);
    assert_eq!(status("gcd", "measure decreases"), [true]);
    assert_eq!(status("countdown", "measure not negative"), [false]);
    assert_eq!(status("stuck", "measure decreases"), [false]);
    assert_eq!(status("halvings", "loop measure decreases"), [true]);
    assert_eq!(status("spin", "loop measure decreases"), [false]);
}
