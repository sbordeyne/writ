//! Soundness fuzzing: random programs are verified, then run with generated
//! inputs. A runtime check that fails must never belong to an obligation
//! `writ verify` proved. `WRIT_FUZZ=<n>` runs n programs instead of the default.

use writ::program::{
    PropertyOptions, SourceFile, TestOptions, TestOutcome, run_tests_with, verify,
};
use writ::span::Span;
use writ::verify::{Status, solve, solver};

mod common;

use common::fuzz::{Rng, function, looping};

/// The obligations a runtime failure belongs to: those with the smallest
/// span containing it, narrowed to the loop invariant check the message
/// names. The failure is unsound only if all of them were proved.
fn proved_owner(spans: &[(Span, String, bool)], failure: Span, message: &str) -> Option<Span> {
    let containing = spans
        .iter()
        .filter(|(s, _, _)| s.lo <= failure.lo && failure.hi <= s.hi);
    let smallest = containing.clone().map(|(s, _, _)| s.hi - s.lo).min()?;
    let kind = if message.contains("does not hold on entry") {
        Some("loop invariant on entry")
    } else if message.contains("does not hold after an iteration") {
        Some("loop invariant preserved")
    } else {
        None
    };
    let owners: Vec<&(Span, String, bool)> = containing
        .filter(|(s, k, _)| s.hi - s.lo == smallest && kind.is_none_or(|kind| k == kind))
        .collect();
    let all_proved = !owners.is_empty() && owners.iter().all(|(_, _, p)| *p);
    all_proved.then(|| owners[0].0)
}

#[test]
fn proved_obligations_never_fail_at_runtime() {
    let Some(z3) = solver() else {
        eprintln!("skipped: no SMT solver installed");
        return;
    };
    let programs: u64 = std::env::var("WRIT_FUZZ")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(12);
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let (mut proved, mut failures) = (0, 0);
    for p in 0..programs {
        let src: String = (0..3)
            .map(|k| match rng.below(2) {
                0 => function(&mut rng, k),
                _ => looping(&mut rng, k),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let file = |src: &str| SourceFile {
            module: "main".to_string(),
            path: "main.writ".to_string(),
            src: src.to_string(),
        };
        let (reports, files) = verify(vec![file(&src)]);
        let Some(mut files) = files else {
            let codes: Vec<_> = reports[0].diagnostics.iter().map(|d| d.code).collect();
            panic!("program {p} does not check ({codes:?}):\n{src}");
        };
        let obligations = &mut files[0].obligations;
        solve(obligations, &z3);
        let spans: Vec<(Span, String, bool)> = obligations
            .iter()
            .map(|o| (o.span, o.kind.clone(), o.status == Status::Proved))
            .collect();
        proved += spans.iter().filter(|(_, _, p)| *p).count();
        let options = TestOptions {
            properties: Some(PropertyOptions { cases: 60, seed: p }),
            ..TestOptions::default()
        };
        let (_, run) = run_tests_with(vec![file(&src)], options);
        for r in run.expect("the program runs") {
            let TestOutcome::Failed { span, message, .. } = &r.outcome else {
                continue;
            };
            failures += 1;
            if let Some(owner) = proved_owner(&spans, *span, message) {
                let text = &src[owner.lo..owner.hi];
                panic!(
                    "unsound: `{text}` was proved, but `{}` fails at runtime: {message}\n{src}",
                    r.name
                );
            }
        }
    }
    eprintln!(
        "{programs} programs: {proved} obligations proved, {failures} runtime failures, none proved"
    );
}
