//! Soundness fuzzing: random programs are verified, then run with generated
//! inputs. A runtime check that fails must never belong to an obligation
//! `writ verify` proved. `WRIT_FUZZ=<n>` runs n programs instead of the default.

use writ::program::{
    PropertyOptions, SourceFile, TestOptions, TestOutcome, run_tests_with, verify,
};
use writ::span::Span;
use writ::verify::{Status, solve, solver};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

fn atom(rng: &mut Rng, vars: &[&str]) -> String {
    match rng.below(3) {
        0 => (rng.below(7) as i64 - 3).to_string(),
        _ => rng.pick(vars).to_string(),
    }
}

/// An `Int` expression over `vars`, `depth` levels deep at most.
fn expr(rng: &mut Rng, vars: &[&str], depth: u32) -> String {
    if depth == 0 || rng.below(3) == 0 {
        return atom(rng, vars);
    }
    match rng.below(6) {
        0 => format!(
            "(if {} then {} else {} end if)",
            cond(rng, vars, depth - 1),
            expr(rng, vars, depth - 1),
            expr(rng, vars, depth - 1)
        ),
        _ => {
            let op = rng.pick(&["+", "-", "*", "/", "%", "+", "-"]);
            format!(
                "({} {op} {})",
                expr(rng, vars, depth - 1),
                expr(rng, vars, depth - 1)
            )
        }
    }
}

fn cond(rng: &mut Rng, vars: &[&str], depth: u32) -> String {
    let op = rng.pick(&["<", "<=", ">", ">=", "==", "!="]);
    format!("{} {op} {}", expr(rng, vars, depth), expr(rng, vars, depth))
}

fn function(rng: &mut Rng, k: usize) -> String {
    let refinement = rng.pick(&["", " where >= 0", " where > -5", " where 0..10"]);
    let ret = rng.pick(&["", " where >= 0", " where != 0"]);
    let mut out = format!("pub fn f{k}(a: Int{refinement}, b: Int) -> Int{ret}\n");
    if rng.below(2) == 0 {
        out.push_str(&format!("    requires {}\n", cond(rng, &["a", "b"], 1)));
    }
    for _ in 0..rng.below(3) {
        let c = cond(rng, &["a", "b", "result"], 1);
        out.push_str(&format!("    ensures {c}\n"));
    }
    out.push_str("    intent \"Fuzzed.\"\ndo\n");
    out.push_str(&format!("    let x = {}\n", expr(rng, &["a", "b"], 2)));
    out.push_str(&format!(
        "    {}\nend f{k}\n",
        expr(rng, &["a", "b", "x"], 3)
    ));
    out
}

/// A function with a counted loop: random invariants, and a random `break`,
/// `continue` or `return` inside.
fn looping(rng: &mut Rng, k: usize) -> String {
    let ret = rng.pick(&["", " where >= 0"]);
    let mut out = format!("pub fn g{k}(a: Int, b: Int) -> Int{ret}\n");
    for _ in 0..rng.below(2) {
        let c = cond(rng, &["a", "b", "result"], 1);
        out.push_str(&format!("    ensures {c}\n"));
    }
    out.push_str("    intent \"Fuzzed.\"\ndo\n");
    out.push_str(&format!("    var s = {}\n", expr(rng, &["a", "b"], 1)));
    out.push_str("    for i in 0..a % 6\n");
    for _ in 0..rng.below(3) {
        let c = cond(rng, &["s", "i", "a", "b"], 1);
        out.push_str(&format!("        invariant {c}\n"));
    }
    out.push_str("    do\n");
    out.push_str(&format!(
        "        s = s + {}\n",
        expr(rng, &["i", "s", "b"], 2)
    ));
    let exit = match rng.below(4) {
        0 => "break".to_string(),
        1 => "continue".to_string(),
        2 => format!("return {}", expr(rng, &["i", "s"], 1)),
        _ => String::new(),
    };
    if !exit.is_empty() {
        let c = cond(rng, &["s", "i", "b"], 1);
        out.push_str(&format!(
            "        if {c} then\n            {exit}\n        end if\n"
        ));
        out.push_str("        s = s - 1\n");
    }
    out.push_str(&format!("    end for\n    s\nend g{k}\n"));
    out
}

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
