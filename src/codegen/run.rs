//! Drives the backend for `writ build` and `writ test --compiled`. A compiled
//! test program runs one test per process, chosen by its number, so a failed
//! contract stops only its own test.

use super::lower::{EntryPoint, Lowering, Unsupported};
use crate::ast::{DeclKind, TestDecl};
use crate::interp::{Outcome, TestOutcome};
use crate::program::{BuildOptions, BuildOutcome};
use crate::resolve::DefId;
use crate::span::{LineIndex, Span};
use crate::types::env::{Env, Item};
use std::collections::HashSet;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A compiled test that runs longer than this is stopped.
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Compiles the `main` of `modules` into `options.output`. Returns how it
/// ended and what could not be compiled.
pub(crate) fn build(
    env: &Env,
    modules: &[usize],
    proven: &HashSet<(usize, Span)>,
    paths: &[String],
    options: &BuildOptions,
) -> (BuildOutcome, Vec<Unsupported>) {
    let mains: Vec<DefId> = modules
        .iter()
        .map(|m| DefId(format!("{}::main", env.module_names[*m])))
        .filter(|d| matches!(env.items.get(d), Some(Item::Fn { .. })))
        .collect();
    let def = match mains.as_slice() {
        [def] => def.clone(),
        [] => {
            return (
                BuildOutcome::Failed("no `pub fn main` to build: add one".to_string()),
                Vec::new(),
            );
        }
        _ => {
            let names: Vec<&str> = mains.iter().map(|d| d.0.as_str()).collect();
            return (
                BuildOutcome::Failed(format!(
                    "several modules define `main`: {}",
                    names.join(", ")
                )),
                Vec::new(),
            );
        }
    };
    let (program, results) = Lowering::new(env, proven, paths).program(&[EntryPoint::Main(def)]);
    if let Some(Err(u)) = results.into_iter().next() {
        return (BuildOutcome::Unsupported, vec![u]);
    }
    let outcome = super::object(&program, options.compiler)
        .and_then(|obj| super::link(&obj, false, program.uses_sqlite(), &options.output));
    match outcome {
        Ok(()) => (BuildOutcome::Built, Vec::new()),
        Err(e) => (BuildOutcome::Failed(e), Vec::new()),
    }
}

/// Runs the tests of `modules` compiled. A test the backend cannot compile
/// yet is skipped, with the reason.
pub(crate) fn tests(
    env: &Env,
    modules: &[usize],
    proven: &HashSet<(usize, Span)>,
    paths: &[String],
    compiler: super::Compiler,
) -> Vec<TestOutcome> {
    let mut found: Vec<(usize, &TestDecl)> = Vec::new();
    for &m in modules {
        for decl in &env.modules[m].ast.decls {
            if let DeclKind::Test(t) = &decl.kind {
                found.push((m, t));
            }
        }
    }
    let entries: Vec<EntryPoint> = found
        .iter()
        .map(|(module, decl)| EntryPoint::Test {
            module: *module,
            decl,
        })
        .collect();
    let (program, results) = Lowering::new(env, proven, paths).program(&entries);
    let scratch = super::Scratch::new();
    let built = scratch
        .as_ref()
        .map_err(|e| format!("cannot create a build directory: {e}"))
        .and_then(|dir| {
            let exe = dir.0.join("tests");
            let obj = super::object(&program, compiler)?;
            super::link(&obj, true, program.uses_sqlite(), &exe)?;
            Ok(exe)
        });
    let outcome = |(m, t): &(usize, &TestDecl), result: Outcome| TestOutcome {
        module: *m,
        name: t.name.clone(),
        result,
        cases: 0,
    };
    let run: Vec<Option<usize>> = results.iter().map(|r| r.as_ref().ok().copied()).collect();
    let ran = match &built {
        Ok(exe) => run_all(exe, &run, &found),
        Err(e) => found
            .iter()
            .map(|(m, t)| Outcome::Failed {
                message: format!("the compiled tests did not build: {e}"),
                module: *m,
                span: t.span,
            })
            .collect(),
    };
    found
        .iter()
        .zip(results)
        .zip(ran)
        .map(|((test, result), ran)| match result {
            Err(u) => outcome(test, Outcome::Skipped(skip_reason(env, paths, &u))),
            Ok(_) => outcome(test, ran),
        })
        .collect()
}

fn skip_reason(env: &Env, paths: &[String], u: &Unsupported) -> String {
    let pos = LineIndex::new(env.modules[u.module].src).position(u.span.lo);
    let path = paths.get(u.module).map_or("?", String::as_str);
    format!("not compiled: {} ({path}:{}:{})", u.what, pos.line, pos.col)
}

/// Runs the entry of each compiled test, several at a time.
fn run_all(exe: &Path, entries: &[Option<usize>], tests: &[(usize, &TestDecl)]) -> Vec<Outcome> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<Outcome>>> = Mutex::new((0..entries.len()).map(|_| None).collect());
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= entries.len() {
                        break;
                    }
                    let Some(entry) = entries[i] else {
                        continue;
                    };
                    let (m, t) = tests[i];
                    let result = run_one(exe, entry, m, t.span);
                    out.lock().expect("no worker panics")[i] = Some(result);
                }
            });
        }
    });
    out.into_inner()
        .expect("no worker panics")
        .into_iter()
        .map(|o| o.unwrap_or(Outcome::Passed))
        .collect()
}

fn run_one(exe: &Path, entry: usize, module: usize, span: Span) -> Outcome {
    let failed = |message: String| Outcome::Failed {
        message,
        module,
        span,
    };
    let child = Command::new(exe)
        .arg(entry.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return failed(format!("cannot run the compiled test: {e}")),
    };
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() > TEST_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return failed(format!(
                    "the compiled test ran longer than {} s",
                    TEST_TIMEOUT.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => return failed(format!("cannot wait for the compiled test: {e}")),
        }
    };
    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        use std::io::Read;
        let _ = pipe.read_to_string(&mut stdout);
    }
    match parse_report(&stdout) {
        Some(Report::Leak(count)) => failed(format!("compiled code leaked {count} objects")),
        Some(Report::Outcome(o)) => o,
        None => failed(format!("the compiled test crashed: {status}")),
    }
}

enum Report {
    Outcome(Outcome),
    /// The test passed but left objects allocated.
    Leak(String),
}

/// `PASS`, `LEAK\t<count>`, or `FAIL\t<module>\t<lo>\t<hi>` followed by the message.
fn parse_report(stdout: &str) -> Option<Report> {
    if stdout.starts_with("PASS") {
        return Some(Report::Outcome(Outcome::Passed));
    }
    if let Some(count) = stdout.strip_prefix("LEAK\t") {
        return Some(Report::Leak(count.trim().to_string()));
    }
    let (head, message) = stdout.split_once('\n')?;
    let mut fields = head.strip_prefix("FAIL\t")?.split('\t');
    let mut number = || fields.next()?.parse::<usize>().ok();
    let (module, lo, hi) = (number()?, number()?, number()?);
    Some(Report::Outcome(Outcome::Failed {
        message: message.strip_suffix('\n').unwrap_or(message).to_string(),
        module,
        span: Span::new(lo, hi),
    }))
}
