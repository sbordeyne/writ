//! A program: the standard library plus the user's source files. Each file is
//! a module named after its path under the source root (`bank/accounts.writ`
//! is `bank.accounts`). `check` runs the whole front end over a program.

use crate::ast::Module;
use crate::diagnostic::Diagnostic;
use crate::parser::{MAX_DIAGNOSTICS, parse};
use crate::resolve::{ModuleInput, Reference, Resolution, resolve};
use crate::types::{FnCaps, Hole, TypeInput, typecheck};
use std::path::Path;

/// The standard library stubs, compiled into the binary.
const STD: &[(&str, &str)] = &[
    ("std.prelude", include_str!("../std/prelude.writ")),
    ("std.bits", include_str!("../std/bits.writ")),
    ("std.bytes", include_str!("../std/bytes.writ")),
    ("std.cache", include_str!("../std/cache.writ")),
    ("std.tasks", include_str!("../std/tasks.writ")),
    ("std.cli", include_str!("../std/cli.writ")),
    ("std.resilience", include_str!("../std/resilience.writ")),
    ("std.testing", include_str!("../std/testing.writ")),
    ("std.collections", include_str!("../std/collections.writ")),
    ("std.console", include_str!("../std/console.writ")),
    ("std.compress", include_str!("../std/compress.writ")),
    ("std.config", include_str!("../std/config.writ")),
    ("std.crypto", include_str!("../std/crypto.writ")),
    ("std.csv", include_str!("../std/csv.writ")),
    ("std.data", include_str!("../std/data.writ")),
    ("std.diff", include_str!("../std/diff.writ")),
    ("std.encoding", include_str!("../std/encoding.writ")),
    ("std.env", include_str!("../std/env.writ")),
    ("std.db", include_str!("../std/db.writ")),
    ("std.graph", include_str!("../std/graph.writ")),
    ("std.glob", include_str!("../std/glob.writ")),
    ("std.hash", include_str!("../std/hash.writ")),
    ("std.http", include_str!("../std/http.writ")),
    ("std.ini", include_str!("../std/ini.writ")),
    ("std.json", include_str!("../std/json.writ")),
    ("std.log", include_str!("../std/log.writ")),
    ("std.math", include_str!("../std/math.writ")),
    ("std.money", include_str!("../std/money.writ")),
    ("std.search", include_str!("../std/search.writ")),
    ("std.semver", include_str!("../std/semver.writ")),
    ("std.sql", include_str!("../std/sql.writ")),
    ("std.stats", include_str!("../std/stats.writ")),
    ("std.text", include_str!("../std/text.writ")),
    ("std.fs", include_str!("../std/fs.writ")),
    ("std.net", include_str!("../std/net.writ")),
    ("std.path", include_str!("../std/path.writ")),
    ("std.process", include_str!("../std/process.writ")),
    ("std.random", include_str!("../std/random.writ")),
    ("std.regex", include_str!("../std/regex.writ")),
    ("std.time", include_str!("../std/time.writ")),
    ("std.toml", include_str!("../std/toml.writ")),
    ("std.url", include_str!("../std/url.writ")),
    ("std.uuid", include_str!("../std/uuid.writ")),
    ("std.websocket", include_str!("../std/websocket.writ")),
    ("std.yaml", include_str!("../std/yaml.writ")),
    // Empty since its capabilities moved; `use std.sys.X` gets a fix (Q31).
    ("std.sys", include_str!("../std/sys.writ")),
];

#[derive(Clone, Debug)]
pub struct SourceFile {
    /// Dotted module path, e.g. `bank.accounts`.
    pub module: String,
    /// Where the source came from, for messages.
    pub path: String,
    pub src: String,
}

pub struct FileReport {
    pub module: String,
    pub path: String,
    pub src: String,
    pub ast: Module,
    /// Syntax and resolution diagnostics, sorted by position and capped.
    pub diagnostics: Vec<Diagnostic>,
    pub truncated: bool,
    /// `None` if the file has syntax errors.
    pub resolution: Option<Resolution>,
    /// Typed holes, with their expected types. Empty if the file was not type checked.
    pub holes: Vec<Hole>,
    /// Capability parameters of each function: every effect it can have.
    pub caps: Vec<FnCaps>,
    /// The type of each checked expression, sorted by span. Empty for the standard library.
    pub types: Vec<(crate::span::Span, String)>,
    /// Method and field names after a `.`, resolved by the type checker.
    pub method_refs: Vec<Reference>,
    pub is_std: bool,
}

impl FileReport {
    /// True if there are no errors. Warnings do not count.
    pub fn is_ok(&self) -> bool {
        !crate::diagnostic::fails(&self.diagnostics, false)
    }
}

pub fn std_sources() -> Vec<SourceFile> {
    STD.iter()
        .map(|(module, src)| SourceFile {
            module: module.to_string(),
            path: format!("<{module}>"),
            src: src.to_string(),
        })
        .collect()
}

/// Parses and resolves `files` together with the standard library. Returns
/// one report per user file, in order, followed by one per std module.
pub fn check(files: Vec<SourceFile>) -> Vec<FileReport> {
    analyze(files, Jobs::default()).0
}

/// The verification obligations of one file.
pub struct FileObligations {
    pub path: String,
    pub src: String,
    pub obligations: Vec<crate::verify::Obligation>,
}

/// Checks `files`, then, if none of them has an error, builds the SMT
/// obligations of their contracts (not solved yet: see `verify::solve`).
pub fn verify(files: Vec<SourceFile>) -> (Vec<FileReport>, Option<Vec<FileObligations>>) {
    let (reports, done) = analyze(
        files,
        Jobs {
            verify: true,
            ..Jobs::default()
        },
    );
    let obligations = done.obligations;
    (reports, obligations)
}

pub use crate::interp::PropertyOptions;
use std::collections::HashSet;

/// Verifies `files` and returns the refuted obligations as W0500 warnings,
/// by file path. `None` when there is no solver or the program has errors.
pub fn refuted(
    files: Vec<SourceFile>,
    cache: Option<&Path>,
) -> Option<std::collections::HashMap<String, Vec<Diagnostic>>> {
    let solver = crate::verify::solver()?;
    let (_, files) = verify(files);
    let mut out = std::collections::HashMap::new();
    for mut f in files? {
        crate::verify::solve_cached(&mut f.obligations, &solver, cache);
        let found: Vec<Diagnostic> = f
            .obligations
            .iter()
            .filter_map(crate::verify::refutation)
            .collect();
        out.insert(f.path, found);
    }
    Some(out)
}

/// The results of a `writ test` run.
pub struct TestRun {
    pub results: Vec<TestResult>,
    /// Obligations proved before running (with `verified`).
    pub proved: usize,
    /// Runtime checks skipped because their obligation was proved.
    pub skipped_checks: usize,
    /// The same checks, by obligation, in source order.
    pub skipped: Vec<SkippedCheck>,
}

/// A proved obligation whose runtime check was skipped `count` times.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SkippedCheck {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub bytes: [usize; 2],
    /// The source of the clause, refinement or call checked.
    pub text: String,
    pub count: usize,
}

impl IntoIterator for TestRun {
    type Item = TestResult;
    type IntoIter = std::vec::IntoIter<TestResult>;

    fn into_iter(self) -> Self::IntoIter {
        self.results.into_iter()
    }
}

/// Proves the obligations of `modules`; returns the proved ones as (module,
/// span), the keys under which the interpreter skips their runtime checks.
fn proven_obligations(
    env: &crate::types::env::Env,
    modules: &[usize],
) -> HashSet<(usize, crate::span::Span)> {
    let Some(solver) = crate::verify::solver() else {
        return HashSet::new();
    };
    let mut out = HashSet::new();
    for &m in modules {
        let mut obligations = crate::verify::obligations(env, m);
        crate::verify::solve(&mut obligations, &solver);
        // A check is skipped only when every obligation at its span is proved.
        let open: HashSet<crate::span::Span> = obligations
            .iter()
            .filter(|o| o.status != crate::verify::Status::Proved)
            .map(|o| o.span)
            .collect();
        for o in obligations.iter().filter(|o| !open.contains(&o.span)) {
            out.insert((m, o.span));
        }
    }
    out
}

/// What `writ test` runs.
#[derive(Clone, Copy, Debug, Default)]
pub struct TestOptions {
    /// Prove contracts first, and skip the runtime checks of proved ones.
    pub verified: bool,
    /// Also test every public function with generated inputs.
    pub properties: Option<PropertyOptions>,
    /// Run the tests compiled to native code instead of interpreted.
    pub compiled: bool,
    /// The code generator compiled tests use.
    pub compiler: crate::codegen::Compiler,
}

/// What `writ build` produces.
#[derive(Clone, Debug)]
pub struct BuildOptions {
    pub compiler: crate::codegen::Compiler,
    /// The executable to write.
    pub output: std::path::PathBuf,
    /// Prove contracts first, and leave the proved checks out of the program.
    pub verified: bool,
}

/// How `writ build` ended, once the program checked.
#[derive(Debug, PartialEq)]
pub enum BuildOutcome {
    Built,
    /// Constructs the backend cannot compile yet, reported as E0600.
    Unsupported,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestKind {
    /// A `test` block.
    Test,
    /// A public function called with generated inputs.
    Property,
}

/// The result of one `test` block or one property.
pub struct TestResult {
    /// Path of the file that declares the test or function.
    pub path: String,
    pub name: String,
    pub kind: TestKind,
    /// Inputs tried, for a property.
    pub cases: usize,
    pub outcome: TestOutcome,
}

pub enum TestOutcome {
    Passed,
    /// The failure message, and the file and span it points at.
    Failed {
        message: String,
        path: String,
        src: String,
        span: crate::span::Span,
    },
    Skipped(String),
}

/// Checks `files`, then, if none of them has an error, runs their tests.
/// Returns the reports and, when the tests ran, their results.
pub fn run_tests(files: Vec<SourceFile>) -> (Vec<FileReport>, Option<TestRun>) {
    run_tests_with(files, TestOptions::default())
}

/// Like `run_tests`, with every option.
pub fn run_tests_with(
    files: Vec<SourceFile>,
    options: TestOptions,
) -> (Vec<FileReport>, Option<TestRun>) {
    let (reports, done) = analyze(
        files,
        Jobs {
            tests: Some(options),
            ..Jobs::default()
        },
    );
    (reports, done.tests)
}

/// Checks `files`, then, if none of them has an error, compiles their
/// `main` into an executable.
pub fn build(
    files: Vec<SourceFile>,
    options: &BuildOptions,
) -> (Vec<FileReport>, Option<BuildOutcome>) {
    let (reports, done) = analyze(
        files,
        Jobs {
            build: Some(options),
            ..Jobs::default()
        },
    );
    (reports, done.built)
}

/// How `writ run` ended.
#[derive(Debug, PartialEq)]
pub enum RunOutcome {
    /// The exit status: 0, or the code of an `Env.Exit`.
    Exit(i32),
    /// `main` returned `Err` with this error.
    Error(String),
    /// A contract or runtime check failed.
    Failed {
        message: String,
        path: String,
        src: String,
        span: crate::span::Span,
    },
}

/// Checks `files`, then, if none of them has an error, runs their `main` in
/// the interpreter with real capabilities and `args` as its arguments.
pub fn run(files: Vec<SourceFile>, args: Vec<String>) -> (Vec<FileReport>, Option<RunOutcome>) {
    let (reports, done) = analyze(
        files,
        Jobs {
            run: Some(args),
            ..Jobs::default()
        },
    );
    (reports, done.ran)
}

/// What `analyze` does after checking.
#[derive(Default)]
struct Jobs<'o> {
    tests: Option<TestOptions>,
    verify: bool,
    build: Option<&'o BuildOptions>,
    /// Run `main` with these arguments.
    run: Option<Vec<String>>,
}

/// What the jobs produced; each is `None` when not asked for or when the
/// program has errors.
struct Done {
    tests: Option<TestRun>,
    obligations: Option<Vec<FileObligations>>,
    built: Option<BuildOutcome>,
    ran: Option<RunOutcome>,
}

/// Parses, resolves and type checks, then does the `jobs`.
fn analyze(files: Vec<SourceFile>, jobs: Jobs) -> (Vec<FileReport>, Done) {
    let Jobs {
        tests,
        verify,
        build,
        run,
    } = jobs;
    let user_count = files.len();
    let all: Vec<SourceFile> = files.into_iter().chain(std_sources()).collect();
    // The standard library never changes within a process: parse it once.
    static STD_PARSED: std::sync::OnceLock<Vec<crate::parser::ParseResult>> =
        std::sync::OnceLock::new();
    let std_parsed = STD_PARSED.get_or_init(|| STD.iter().map(|(_, src)| parse(src)).collect());
    let parsed: Vec<_> = all
        .iter()
        .enumerate()
        .map(|(i, f)| match i.checked_sub(user_count) {
            Some(k) => std_parsed[k].clone(),
            None => parse(&f.src),
        })
        .collect();
    let inputs: Vec<ModuleInput> = all
        .iter()
        .zip(&parsed)
        .map(|(f, p)| ModuleInput {
            name: &f.module,
            ast: &p.module,
            src: &f.src,
            parse_ok: p.is_ok(),
        })
        .collect();
    let outputs = resolve(&inputs);
    // A plain check needs std's signatures only; running code needs its bodies typed.
    let std_bodies =
        user_count == 0 || tests.is_some() || verify || build.is_some() || run.is_some();
    let type_inputs: Vec<TypeInput> = inputs
        .iter()
        .zip(&outputs)
        .enumerate()
        .map(|(i, (m, out))| TypeInput {
            name: m.name,
            ast: m.ast,
            src: m.src,
            resolution: out.resolution.as_ref(),
            check: !crate::diagnostic::fails(&out.diagnostics, false)
                && (i < user_count || std_bodies),
        })
        .collect();
    let mut typed = typecheck(&type_inputs);
    let type_names: Vec<Vec<(crate::span::Span, String)>> = typed
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let mut names: Vec<_> = match i < user_count {
                true => t.types.iter().map(|(s, ty)| (*s, ty.to_string())).collect(),
                false => Vec::new(),
            };
            names.sort_by_key(|(s, _)| (s.lo, s.hi));
            names
        })
        .collect();
    let env = crate::types::env::Env::build(&type_inputs).with_types(&mut typed);
    let user_ok = (0..user_count).all(|i| {
        let errors = |d: &[crate::diagnostic::Diagnostic]| crate::diagnostic::fails(d, false);
        !errors(&parsed[i].diagnostics)
            && !errors(&outputs[i].diagnostics)
            && !errors(&typed[i].diagnostics)
    });
    let results = match tests {
        Some(options) if user_ok => {
            let modules: Vec<usize> = (0..user_count).collect();
            // Deep recursion in a test must hit the interpreter's depth limit, not the stack.
            let proven = if options.verified {
                proven_obligations(&env, &modules)
            } else {
                HashSet::new()
            };
            let paths: Vec<String> = all.iter().map(|f| f.path.clone()).collect();
            let (outcomes, skipped_checks) = if options.compiled {
                let outcomes =
                    crate::codegen::run::tests(&env, &modules, &proven, &paths, options.compiler);
                let tagged = outcomes.into_iter().map(|t| (TestKind::Test, t)).collect();
                (tagged, std::collections::HashMap::new())
            } else {
                std::thread::scope(|scope| {
                    std::thread::Builder::new()
                        .stack_size(1 << 29)
                        .spawn_scoped(scope, || {
                            let mut interp = crate::interp::Interp::new(&env, &proven);
                            let tests = crate::interp::run_tests(&mut interp, &modules);
                            let props = options
                                .properties
                                .map(|p| crate::interp::run_properties(&mut interp, &modules, p));
                            let tagged = tests.into_iter().map(|t| (TestKind::Test, t));
                            let props =
                                props.into_iter().flatten().map(|t| (TestKind::Property, t));
                            (tagged.chain(props).collect::<Vec<_>>(), interp.skipped)
                        })
                        .expect("the test thread starts")
                        .join()
                        .expect("the interpreter does not panic")
                })
            };
            let results = outcomes
                .into_iter()
                .map(|(kind, o)| TestResult {
                    path: all[o.module].path.clone(),
                    name: o.name,
                    kind,
                    cases: o.cases,
                    outcome: match o.result {
                        crate::interp::Outcome::Passed => TestOutcome::Passed,
                        crate::interp::Outcome::Skipped(why) => TestOutcome::Skipped(why),
                        crate::interp::Outcome::Failed {
                            message,
                            module,
                            span,
                        } => TestOutcome::Failed {
                            message,
                            path: all[module].path.clone(),
                            src: all[module].src.clone(),
                            span,
                        },
                    },
                })
                .collect();
            let mut skipped: Vec<SkippedCheck> = skipped_checks
                .into_iter()
                .map(|((module, span), count)| {
                    let file = &all[module];
                    let pos = crate::span::LineIndex::new(&file.src).position(span.lo);
                    SkippedCheck {
                        file: file.path.clone(),
                        line: pos.line,
                        col: pos.col,
                        bytes: [span.lo, span.hi],
                        text: file.src.get(span.lo..span.hi).unwrap_or("").to_string(),
                        count,
                    }
                })
                .collect();
            skipped.sort_by(|a, b| (&a.file, a.bytes).cmp(&(&b.file, b.bytes)));
            Some(TestRun {
                results,
                proved: proven.len(),
                skipped_checks: skipped.iter().map(|s| s.count).sum(),
                skipped,
            })
        }
        _ => None,
    };
    let mut extra: Vec<(usize, Diagnostic)> = Vec::new();
    let built = match build {
        Some(options) if user_ok => {
            let modules: Vec<usize> = (0..user_count).collect();
            let proven = if options.verified {
                proven_obligations(&env, &modules)
            } else {
                HashSet::new()
            };
            let paths: Vec<String> = all.iter().map(|f| f.path.clone()).collect();
            let (outcome, unsupported) =
                crate::codegen::run::build(&env, &modules, &proven, &paths, options);
            extra.extend(unsupported.into_iter().map(|u| {
                let d = Diagnostic::error(
                    crate::diagnostic::codes::NOT_COMPILED,
                    u.span,
                    format!("`writ build` cannot compile {} yet", u.what),
                )
                .with_help(
                    "run the program with `writ run` meanwhile, or rewrite this part without it",
                );
                (u.module, d)
            }));
            Some(outcome)
        }
        _ => None,
    };
    let ran = match run {
        Some(args) if user_ok => Some(run_main(&env, user_count, &all, args)),
        _ => None,
    };
    let obligations = (verify && user_ok).then(|| {
        (0..user_count)
            .map(|i| FileObligations {
                path: all[i].path.clone(),
                src: all[i].src.clone(),
                obligations: crate::verify::obligations(&env, i),
            })
            .collect()
    });
    drop(type_inputs);
    let reports = all
        .into_iter()
        .zip(parsed)
        .zip(outputs)
        .zip(typed)
        .zip(type_names)
        .enumerate()
        .map(|(i, ((((file, parsed), output), typed), types))| {
            let mut diagnostics = parsed.diagnostics;
            diagnostics.extend(output.diagnostics);
            diagnostics.extend(typed.diagnostics);
            diagnostics.extend(
                extra
                    .iter()
                    .filter(|(m, _)| *m == i)
                    .map(|(_, d)| d.clone()),
            );
            diagnostics.sort_by_key(|d| d.span.lo);
            let mut truncated = parsed.truncated;
            if diagnostics.len() > MAX_DIAGNOSTICS {
                diagnostics.truncate(MAX_DIAGNOSTICS);
                truncated = true;
            }
            FileReport {
                module: file.module,
                path: file.path,
                src: file.src,
                ast: parsed.module,
                diagnostics,
                truncated,
                resolution: output.resolution,
                holes: typed.holes,
                caps: typed.caps,
                types,
                method_refs: typed
                    .method_refs
                    .into_iter()
                    .map(|(span, target)| Reference {
                        span,
                        name: target.0.rsplit("::").next().unwrap_or("").to_string(),
                        target,
                    })
                    .collect(),
                is_std: i >= user_count,
            }
        })
        .collect();
    let done = Done {
        tests: results,
        obligations,
        built,
        ran,
    };
    (reports, done)
}

/// Runs the program's `main` in the interpreter, on a thread with a deep stack.
fn run_main(
    env: &crate::types::env::Env,
    user_count: usize,
    all: &[SourceFile],
    args: Vec<String>,
) -> RunOutcome {
    let mains: Vec<crate::resolve::DefId> = (0..user_count)
        .map(|m| crate::resolve::DefId(format!("{}::main", env.module_names[m])))
        .filter(|d| matches!(env.items.get(d), Some(crate::types::env::Item::Fn { .. })))
        .collect();
    let def = match mains.as_slice() {
        [def] => def.clone(),
        [] => return RunOutcome::Error("no `pub fn main` to run: add one".to_string()),
        _ => return RunOutcome::Error("several modules define `main`".to_string()),
    };
    let proven = HashSet::new();
    let ending = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(1 << 29)
            .spawn_scoped(scope, || {
                crate::interp::Interp::real(env, &proven, args).run_main(&def)
            })
            .expect("the program thread starts")
            .join()
            .expect("the interpreter does not panic")
    });
    match ending {
        crate::interp::Ending::Status(code) => RunOutcome::Exit(code),
        crate::interp::Ending::Error(e) => RunOutcome::Error(e),
        crate::interp::Ending::Failed {
            message,
            module,
            span,
        } => RunOutcome::Failed {
            message,
            path: all[module].path.clone(),
            src: all[module].src.clone(),
            span,
        },
    }
}

/// Checks one source text as module `module`, with the standard library.
pub fn check_source(module: &str, src: &str) -> FileReport {
    let file = SourceFile {
        module: module.to_string(),
        path: module.to_string(),
        src: src.to_string(),
    };
    check(vec![file]).swap_remove(0)
}

/// Module name of a file on its own: its file stem (`examples/bank.writ` is `bank`).
pub fn module_name_of_file(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "main".to_string())
}

/// Checks `src`, the text of `file`, as a module of the source root `root`, so
/// that it sees its sibling modules (D035). The text on disk is replaced by `src`.
pub fn check_in_root(root: &Path, file: &Path, src: &str) -> std::io::Result<FileReport> {
    let module = module_name_in_root(root, file)?;
    let mut files = load_dir(root)?;
    files.retain(|f| f.module != module);
    files.push(SourceFile {
        module: module.clone(),
        path: file.display().to_string(),
        src: src.to_string(),
    });
    let report = check(files)
        .into_iter()
        .find(|r| r.module == module && !r.is_std)
        .expect("the checked file has a report");
    Ok(report)
}

/// `root/a/b.writ` is module `a.b`.
pub fn module_name_in_root(root: &Path, file: &Path) -> std::io::Result<String> {
    let root = root.canonicalize()?;
    let file = file.canonicalize()?;
    let relative = file.strip_prefix(&root).map_err(|_| {
        std::io::Error::other(format!(
            "{} is not under the source root {}",
            file.display(),
            root.display()
        ))
    })?;
    Ok(module_path(relative))
}

fn module_path(relative: &Path) -> String {
    relative
        .with_extension("")
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(".")
}

/// Every `.writ` file under `root`, as modules named after their relative path.
pub fn load_dir(root: &Path) -> std::io::Result<Vec<SourceFile>> {
    let mut files = Vec::new();
    collect_dir(root, root, &mut files)?;
    files.sort_by(|a, b| a.module.cmp(&b.module));
    Ok(files)
}

fn collect_dir(root: &Path, dir: &Path, out: &mut Vec<SourceFile>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let hidden = path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if hidden {
            continue;
        }
        if path.is_dir() {
            collect_dir(root, &path, out)?;
        } else if path.extension().is_some_and(|e| e == "writ") {
            let module = module_path(path.strip_prefix(root).unwrap_or(&path));
            out.push(SourceFile {
                module,
                path: path.display().to_string(),
                src: std::fs::read_to_string(&path)?,
            });
        }
    }
    Ok(())
}
