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
    let fib = obs.iter().find(|o| o.function == "fibonacci").unwrap();
    assert_eq!(
        fib.status,
        Status::Unsupported {
            reason: "`var`".to_string()
        }
    );
    let search = obs.iter().find(|o| o.function == "binary_search").unwrap();
    assert_eq!(
        search.status,
        Status::Unsupported {
            reason: "type `List<Int>`".to_string()
        }
    );
    assert!(
        obs.iter()
            .any(|o| o.function == "gcd" && o.status == Status::Pending)
    );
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
    assert_eq!(status[3], "proved");
    assert_eq!(status[4], "proved");
    assert_eq!(status[5], "proved");
    assert!(status[6].starts_with("failed"), "{status:?}");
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
        run.proved, 5,
        "abs (2), half (1), quarter (2); bad_abs and careless are refuted"
    );
    assert_eq!(run.skipped_checks, 2, "abs's result refinement and ensures");
    assert!(matches!(run.results[0].outcome, TestOutcome::Passed));
    let TestOutcome::Failed { message, .. } = &run.results[1].outcome else {
        panic!("bad_abs's unproved refinement still runs");
    };
    assert_eq!(message, "the result must satisfy `>= 0`, but it is -3");
}
