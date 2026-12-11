//! `writ` command-line front end.
//!
//! ```text
//! writ check  <file|dir|-> [--json] [--deny-warnings] [--verify]
//!                                          report syntax and name-resolution diagnostics;
//!                                          warnings fail only when denied; --verify adds a
//!                                          warning for each contract the solver refutes
//! writ parse  <file|-> [--json]           print the AST (and, with --json, the resolution)
//! writ holes  <file|-> [--json]           list typed holes with their expected types
//! writ caps   <file|-> [--json]           list the capabilities (effects) of each function
//! writ verify <file|dir> [--json] [--smt] [--no-cache]
//!                                          prove contracts with an SMT solver (z3); results are
//!                                          cached in .writ-cache/ by a hash of each obligation
//! writ test   <file|dir> [--json] [--verified] [--compiled [--compiler cranelift|llvm]]
//!             [--properties [--cases N] [--seed N]]
//!                                          run the tests, checking contracts at runtime;
//!                                          --properties also calls every `pub fn` with
//!                                          generated valid inputs; --compiled runs them as
//!                                          native code (--compiler implies it)
//! writ run    <file|dir> [-- ARGS...]     run `main` in the interpreter, with the real terminal,
//!                                          environment, clock, randomness and files; exits
//!                                          with its status (101 when a contract fails)
//! writ build  <file|dir> [--compiler cranelift|llvm] [-o OUT] [--verified]
//!                                          compile `main` into a native executable; with
//!                                          --verified, proved checks are left out
//! writ query  <file|dir> <at|refs|callers|matches> [--at LINE:COL] [--name NAME] [--json]
//!                                          answer questions for agents: what is at a position
//!                                          (type, name, definition), the uses or callers of a
//!                                          definition, the `match`es over an enum
//! writ hash   <file|dir> [--json]          the content hash of every declaration
//! writ doc    <file|dir>                   the public surface as Markdown: intents,
//!                                          signatures, contracts and capabilities
//! writ diff   <old> <new> | --rev REV <path> [--json|--markdown]
//!                                          what changed between two versions, declaration by
//!                                          declaration: signature, contract, capabilities,
//!                                          intent, visibility or body; exits 1 if anything did
//! writ lsp                                 serve the Language Server Protocol on stdio
//! writ tokens <file|-> [--json]           print the token stream
//! writ fmt    <file|-> [--check|--write]  print the canonical form
//! writ fix    <file|-> [--write]          apply every machine-applicable fix
//! ```
//!
//! A single file is checked on its own, as the module named after its file
//! stem, unless `--root <dir>` names its source root. A directory is a source
//! root: every `.writ` file under it is a module named after its relative
//! path, and the modules can import each other.

use serde_json::json;
use std::io::Read;
use std::path::Path;
use std::process::ExitCode;
use writ::diagnostic::{fails, summary};
use writ::program::{self, FileReport, SourceFile, TestOutcome};
use writ::{
    Diagnostic, LineIndex, MAX_DIAGNOSTICS, apply_fixes_counted, format_module, lex, parse,
};

/// The flags that take no value.
const KNOWN_FLAGS: &[&str] = &[
    "--check",
    "--compiled",
    "--deny-warnings",
    "--json",
    "--markdown",
    "--no-cache",
    "--properties",
    "--smt",
    "--verified",
    "--verify",
    "--write",
];

const USAGE: &str = "usage: writ <check|parse|holes|caps|test|verify|query|tokens|fmt|fix> <file|dir|-> [--root <dir>] [--json] [--deny-warnings] [--check] [--write]\n       writ build <file|dir> [--compiler cranelift|llvm] [-o <out>] [--verified]   |   writ run <file|dir> [-- <args>...]\n       writ diff <old> <new> | --rev <rev> <path> [--json|--markdown]   |   writ hash <file|dir> [--json]   |   writ doc <file|dir>
       writ query <file|dir> <at|refs|callers|matches> [--at LINE:COL] [--name NAME] [--root <dir>] [--json]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((command, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if command == "lsp" {
        let stdin = std::io::stdin();
        return match writ::lsp::serve(stdin.lock(), std::io::stdout()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(2)
            }
        };
    }
    if matches!(command.as_str(), "help" | "--help" | "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    // Everything after `--` belongs to the program `writ run` starts.
    let (rest, program_args) = match rest.iter().position(|a| a == "--") {
        Some(i) => (&rest[..i], rest[i + 1..].to_vec()),
        None => (rest, Vec::new()),
    };
    let flag = |name: &str| rest.iter().any(|a| a == name);
    let mut root: Option<&str> = None;
    let (mut at, mut name, mut rev): (Option<&str>, Option<&str>, Option<&str>) =
        (None, None, None);
    let (mut compiler, mut output): (Option<&str>, Option<&str>) = (None, None);
    let (mut cases, mut seed) = (100usize, 0x5eed_u64);
    let mut files: Vec<&String> = Vec::new();
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        if arg == "--root" {
            let Some(dir) = args.next() else {
                eprintln!("`--root` needs a directory\n{USAGE}");
                return ExitCode::from(2);
            };
            root = Some(dir);
        } else if ["--at", "--name", "--rev", "--compiler", "-o", "--output"]
            .contains(&arg.as_str())
        {
            let Some(value) = args.next() else {
                eprintln!("`{arg}` needs a value\n{USAGE}");
                return ExitCode::from(2);
            };
            match arg.as_str() {
                "--at" => at = Some(value),
                "--name" => name = Some(value),
                "--rev" => rev = Some(value),
                "--compiler" => compiler = Some(value),
                _ => output = Some(value),
            }
        } else if arg == "--cases" || arg == "--seed" {
            let Some(n) = args.next().and_then(|n| n.parse::<u64>().ok()) else {
                eprintln!("`{arg}` needs a number\n{USAGE}");
                return ExitCode::from(2);
            };
            if arg == "--cases" {
                cases = n as usize;
            } else {
                seed = n;
            }
        } else if !arg.starts_with("--") {
            files.push(arg);
        } else if !KNOWN_FLAGS.contains(&arg.as_str()) {
            // A misspelt flag would otherwise be ignored without a word.
            eprintln!("unknown flag `{arg}`\n{USAGE}");
            return ExitCode::from(2);
        }
    }
    if command == "diff" {
        let versions = match (rev, files.as_slice()) {
            (None, [old, new]) => Versions::Paths(old, new),
            (Some(rev), [path]) => Versions::Rev(rev, path),
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        };
        return diff_cmd(versions, flag("--json"), flag("--markdown"));
    }
    if command == "doc" {
        let [path] = files.as_slice() else {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        };
        return doc_cmd(path);
    }
    if command == "hash" {
        let [path] = files.as_slice() else {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        };
        return hash_cmd(path, flag("--json"));
    }
    if command == "query" {
        let [path, kind] = files.as_slice() else {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        };
        return query_cmd(root, path, kind, at, name, flag("--json"));
    }
    let [path] = files.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let ctx = Ctx { root };
    let json = flag("--json");
    let deny = flag("--deny-warnings");
    if command == "check" && Path::new(path).is_dir() {
        return check_dir(path, json, deny, flag("--verify"));
    }
    if command == "verify" {
        return verify_cmd(root, path, json, flag("--smt"), flag("--no-cache"));
    }
    if command == "run" {
        return run_cmd(root, path, program_args);
    }
    if command == "build" {
        return build_cmd(root, path, compiler, output, flag("--verified"));
    }
    if command == "test" {
        if (flag("--compiled") || compiler.is_some()) && flag("--properties") {
            eprintln!("`--properties` runs in the interpreter only: drop `--compiled`");
            return ExitCode::from(2);
        }
        let Some(backend) = writ::codegen::Compiler::parse(compiler.unwrap_or("cranelift")) else {
            eprintln!("unknown compiler: use `--compiler cranelift` or `--compiler llvm`");
            return ExitCode::from(2);
        };
        let options = program::TestOptions {
            verified: flag("--verified"),
            properties: flag("--properties").then_some(program::PropertyOptions { cases, seed }),
            compiled: flag("--compiled") || compiler.is_some(),
            compiler: backend,
        };
        return test_cmd(root, path, json, options);
    }
    let src = match read_source(path) {
        Ok(src) => src,
        Err(e) => {
            eprintln!("error: cannot read {path}: {e}");
            return ExitCode::from(2);
        }
    };
    match command.as_str() {
        "check" => check(&ctx, path, &src, json, deny, flag("--verify")),
        "parse" => parse_cmd(&ctx, path, &src, json, deny),
        "holes" => holes(&ctx, path, &src, json),
        "caps" => caps(&ctx, path, &src, json),
        "tokens" => tokens(&src, json),
        "fmt" => fmt(path, &src, flag("--check"), flag("--write")),
        "fix" => fix(&ctx, path, &src, flag("--write"), deny),
        _ => {
            eprintln!("unknown command `{command}`\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn read_source(path: &str) -> std::io::Result<String> {
    if path == "-" {
        let mut src = String::new();
        std::io::stdin().read_to_string(&mut src)?;
        Ok(src)
    } else {
        std::fs::read_to_string(path)
    }
}

/// Options shared by the commands that check a file.
struct Ctx<'a> {
    root: Option<&'a str>,
}

/// Checks one file: as a module of `--root` when given, otherwise as its own
/// module together with the standard library. Exits on an unreadable root.
fn check_file(ctx: &Ctx, path: &str, src: &str) -> FileReport {
    if let Some(root) = ctx.root
        && path != "-"
    {
        match program::check_in_root(Path::new(root), Path::new(path), src) {
            Ok(report) => return report,
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(2);
            }
        }
    }
    let module = if path == "-" {
        "main".to_string()
    } else {
        program::module_name_of_file(Path::new(path))
    };
    let file = SourceFile {
        module,
        path: path.to_string(),
        src: src.to_string(),
    };
    program::check(vec![file]).swap_remove(0)
}

fn exit_for(diagnostics: &[Diagnostic], deny_warnings: bool) -> ExitCode {
    if fails(diagnostics, deny_warnings) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn print_diagnostics(path: &str, src: &str, diagnostics: &[Diagnostic], truncated: bool) {
    let index = LineIndex::new(src);
    for d in diagnostics {
        eprintln!("{}", d.render(&index, path));
    }
    if let Some(summary) = summary(diagnostics) {
        eprintln!("{summary}");
    }
    if truncated {
        eprintln!("{}", truncation_note());
    }
}

fn truncation_note() -> String {
    format!(
        "note: stopped after {MAX_DIAGNOSTICS} diagnostics; fix these and run again to see the rest"
    )
}

fn diagnostics_json(
    path: &str,
    src: &str,
    diagnostics: &[Diagnostic],
    truncated: bool,
    deny_warnings: bool,
) -> serde_json::Value {
    let index = LineIndex::new(src);
    json!({
        "file": path,
        "ok": !fails(diagnostics, deny_warnings),
        "diagnostics": diagnostics.iter().map(|d| d.to_json(&index)).collect::<Vec<_>>(),
        "truncated": truncated,
    })
}

fn report_json(report: &FileReport, deny: bool) -> serde_json::Value {
    diagnostics_json(
        &report.path,
        &report.src,
        &report.diagnostics,
        report.truncated,
        deny,
    )
}

fn check(ctx: &Ctx, path: &str, src: &str, json: bool, deny: bool, verify: bool) -> ExitCode {
    let mut report = check_file(ctx, path, src);
    if verify {
        match test_files(ctx.root, path) {
            Ok(files) if path != "-" => {
                let cache = cache_root(ctx.root, path)
                    .join(".writ-cache")
                    .join("verify");
                add_refuted(std::slice::from_mut(&mut report), files, &cache);
            }
            _ => eprintln!("note: `--verify` needs a file on disk"),
        }
    }
    if json {
        println!("{}", report_json(&report, deny));
    } else {
        print_report(&report, deny);
    }
    exit_for(&report.diagnostics, deny)
}

fn print_report(report: &FileReport, deny: bool) {
    print_diagnostics(
        &report.path,
        &report.src,
        &report.diagnostics,
        report.truncated,
    );
    if !fails(&report.diagnostics, deny) {
        println!("{}: ok", report.path);
    }
}

fn check_dir(root: &str, json: bool, deny: bool, verify: bool) -> ExitCode {
    let files = match program::load_dir(Path::new(root)) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: cannot read {root}: {e}");
            return ExitCode::from(2);
        }
    };
    let mut reports: Vec<FileReport> = program::check(files.clone())
        .into_iter()
        .filter(|r| !r.is_std)
        .collect();
    if verify {
        let cache = Path::new(root).join(".writ-cache").join("verify");
        add_refuted(&mut reports, files, &cache);
    }
    let failed = reports.iter().any(|r| fails(&r.diagnostics, deny));
    if json {
        let files: Vec<_> = reports.iter().map(|r| report_json(r, deny)).collect();
        println!("{}", json!({ "ok": !failed, "files": files }));
    } else {
        for report in &reports {
            print_report(report, deny);
        }
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// `--verify`: adds a W0500 warning for each refuted contract, once the
/// program has no errors.
fn add_refuted(reports: &mut [FileReport], files: Vec<SourceFile>, cache: &Path) {
    if reports.iter().any(|r| !r.is_ok()) {
        return;
    }
    let Some(mut found) = program::refuted(files, Some(cache)) else {
        eprintln!("note: `--verify` needs an SMT solver: install z3, or set WRIT_SMT");
        return;
    };
    for r in reports {
        if let Some(extra) = found.remove(&r.path) {
            r.diagnostics.extend(extra);
            r.diagnostics.sort_by_key(|d| d.span.lo);
        }
    }
}

/// Where `.writ-cache` lives for a path: the source root, the directory, or
/// the file's directory.
fn cache_root(root: Option<&str>, path: &str) -> std::path::PathBuf {
    match root {
        Some(root) => Path::new(root).to_path_buf(),
        None if Path::new(path).is_dir() => Path::new(path).to_path_buf(),
        None => Path::new(path)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
    }
}

fn parse_cmd(ctx: &Ctx, path: &str, src: &str, json: bool, deny: bool) -> ExitCode {
    let report = check_file(ctx, path, src);
    let ast = serde_json::to_value(&report.ast).expect("AST serializes");
    if json {
        let mut out = report_json(&report, deny);
        out["ast"] = ast;
        out["resolution"] =
            serde_json::to_value(&report.resolution).expect("resolution serializes");
        println!(
            "{}",
            serde_json::to_string_pretty(&out).expect("valid JSON")
        );
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&ast).expect("valid JSON")
        );
        print_diagnostics(path, src, &report.diagnostics, report.truncated);
    }
    exit_for(&report.diagnostics, deny)
}

/// The files `writ test` checks: a whole directory, a file within `--root`, or a file alone.
fn test_files(root: Option<&str>, path: &str) -> std::io::Result<Vec<SourceFile>> {
    if Path::new(path).is_dir() {
        return program::load_dir(Path::new(path));
    }
    let src = read_source(path)?;
    if let Some(root) = root {
        let module = program::module_name_in_root(Path::new(root), Path::new(path))?;
        let mut files = program::load_dir(Path::new(root))?;
        files.retain(|f| f.module != module);
        files.push(SourceFile {
            module,
            path: path.to_string(),
            src,
        });
        return Ok(files);
    }
    let module = program::module_name_of_file(Path::new(path));
    Ok(vec![SourceFile {
        module,
        path: path.to_string(),
        src,
    }])
}

/// Runs the tests and prints one line per test, then a summary.
fn test_cmd(root: Option<&str>, path: &str, json: bool, options: program::TestOptions) -> ExitCode {
    let files = match test_files(root, path) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: cannot read {path}: {e}");
            return ExitCode::from(2);
        }
    };
    let only = (root.is_some() && !Path::new(path).is_dir()).then(|| path.to_string());
    let (reports, results) = program::run_tests_with(files, options);
    let Some(results) = results else {
        for r in reports.iter().filter(|r| !r.is_std && !r.is_ok()) {
            print_diagnostics(&r.path, &r.src, &r.diagnostics, r.truncated);
        }
        eprintln!("tests not run: fix the errors first");
        return ExitCode::from(1);
    };
    let (proved, skipped_checks) = (results.proved, results.skipped_checks);
    let by_obligation = results.skipped.clone();
    let results: Vec<_> = results
        .into_iter()
        .filter(|r| only.as_ref().is_none_or(|p| *p == r.path))
        .collect();
    let (mut passed, mut failed, mut skipped) = (0, 0, 0);
    let mut rows = Vec::new();
    for r in &results {
        match &r.outcome {
            TestOutcome::Passed => {
                passed += 1;
                rows.push(json!({ "file": r.path, "name": r.name, "outcome": "passed" }));
                if !json {
                    println!("{} ... ok{}", label(r), cases(r));
                }
            }
            TestOutcome::Skipped(why) => {
                skipped += 1;
                rows.push(
                    json!({ "file": r.path, "name": r.name, "outcome": "skipped", "message": why }),
                );
                if !json {
                    println!("{} ... skipped: {why}", label(r));
                }
            }
            TestOutcome::Failed {
                message,
                path,
                src,
                span,
            } => {
                failed += 1;
                let pos = LineIndex::new(src).position(span.lo);
                rows.push(json!({
                    "file": r.path, "name": r.name, "outcome": "failed", "message": message,
                    "at": { "file": path, "line": pos.line, "col": pos.col, "bytes": [span.lo, span.hi] },
                }));
                if !json {
                    println!("{} ... FAILED", label(r));
                    println!("    {path}:{}:{}: {message}", pos.line, pos.col);
                }
            }
        }
    }
    if json {
        println!(
            "{}",
            json!({
                "ok": failed == 0, "passed": passed, "failed": failed, "skipped": skipped,
                "proved_obligations": proved, "skipped_checks": skipped_checks, "tests": rows,
                "skipped_by_obligation": by_obligation,
            })
        );
    } else {
        println!("{passed} passed, {failed} failed, {skipped} skipped");
        if options.verified {
            println!("{proved} obligations proved; {skipped_checks} runtime checks skipped");
            for s in &by_obligation {
                let text: String = s.text.split_whitespace().collect::<Vec<_>>().join(" ");
                let text = match text.char_indices().nth(60) {
                    Some((i, _)) => format!("{}...", &text[..i]),
                    None => text,
                };
                println!(
                    "    {:>6}x  {}:{}:{}  `{text}`",
                    s.count, s.file, s.line, s.col
                );
            }
        }
    }
    if failed > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Proves each contract with an SMT solver, or prints the SMT-LIB with `--smt`.
fn run_cmd(root: Option<&str>, path: &str, args: Vec<String>) -> ExitCode {
    let files = match test_files(root, path) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: cannot read {path}: {e}");
            return ExitCode::from(2);
        }
    };
    let (reports, outcome) = program::run(files, args);
    let mut errors = false;
    for r in reports.iter().filter(|r| !r.is_std) {
        if fails(&r.diagnostics, false) {
            print_diagnostics(&r.path, &r.src, &r.diagnostics, r.truncated);
            errors = true;
        }
    }
    match outcome {
        Some(program::RunOutcome::Exit(code)) => ExitCode::from(code.clamp(0, 255) as u8),
        Some(program::RunOutcome::Error(e)) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
        Some(program::RunOutcome::Failed {
            message,
            path,
            src,
            span,
        }) => {
            let pos = LineIndex::new(&src).position(span.lo);
            eprintln!("error: {message}\n  --> {path}:{}:{}", pos.line, pos.col);
            ExitCode::from(101)
        }
        None => {
            if !errors {
                eprintln!("not run: fix the errors first");
            }
            ExitCode::FAILURE
        }
    }
}

fn build_cmd(
    root: Option<&str>,
    path: &str,
    compiler: Option<&str>,
    output: Option<&str>,
    verified: bool,
) -> ExitCode {
    let Some(compiler) = writ::codegen::Compiler::parse(compiler.unwrap_or("cranelift")) else {
        eprintln!("unknown compiler: use `--compiler cranelift` or `--compiler llvm`");
        return ExitCode::from(2);
    };
    let files = match test_files(root, path) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: cannot read {path}: {e}");
            return ExitCode::from(2);
        }
    };
    let stem = Path::new(path.trim_end_matches('/'))
        .file_stem()
        .map_or("main".to_string(), |s| s.to_string_lossy().into_owned());
    let options = program::BuildOptions {
        compiler,
        output: output.map_or_else(|| stem.into(), Into::into),
        verified,
    };
    let (reports, outcome) = program::build(files, &options);
    let mut errors = false;
    for r in reports.iter().filter(|r| !r.is_std) {
        print_diagnostics(&r.path, &r.src, &r.diagnostics, r.truncated);
        errors |= fails(&r.diagnostics, false);
    }
    match outcome {
        Some(program::BuildOutcome::Built) => {
            println!("built {}", options.output.display());
            ExitCode::SUCCESS
        }
        Some(program::BuildOutcome::Failed(e)) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
        Some(program::BuildOutcome::Unsupported) => ExitCode::FAILURE,
        None => {
            if !errors {
                eprintln!("not built: fix the errors first");
            }
            ExitCode::FAILURE
        }
    }
}

fn verify_cmd(
    root: Option<&str>,
    path: &str,
    json: bool,
    smt_only: bool,
    no_cache: bool,
) -> ExitCode {
    let files = match test_files(root, path) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("error: cannot read {path}: {e}");
            return ExitCode::from(2);
        }
    };
    let (reports, files) = program::verify(files);
    let Some(mut files) = files else {
        for r in reports.iter().filter(|r| !r.is_std && !r.is_ok()) {
            print_diagnostics(&r.path, &r.src, &r.diagnostics, r.truncated);
        }
        eprintln!("not verified: fix the errors first");
        return ExitCode::from(1);
    };
    if smt_only {
        for f in &files {
            for o in f.obligations.iter().filter(|o| !o.smt.is_empty()) {
                println!(
                    "; {} `{}`: {} `{}`\n{}",
                    f.path, o.function, o.kind, o.text, o.smt
                );
            }
        }
        return ExitCode::SUCCESS;
    }
    let Some(solver) = writ::verify::solver() else {
        eprintln!("error: no SMT solver: install z3, or set WRIT_SMT to a z3-compatible binary");
        return ExitCode::from(2);
    };
    let mut failed = false;
    let mut rows = Vec::new();
    let cache = (!no_cache).then(|| cache_root(root, path).join(".writ-cache").join("verify"));
    let (mut hits, mut total) = (0, 0);
    for f in &mut files {
        total += f
            .obligations
            .iter()
            .filter(|o| o.status == writ::verify::Status::Pending)
            .count();
        hits += writ::verify::solve_cached(&mut f.obligations, &solver, cache.as_deref());
        let index = LineIndex::new(&f.src);
        for o in &f.obligations {
            let pos = index.position(o.span.lo);
            let at = format!("{}:{}:{}", f.path, pos.line, pos.col);
            use writ::verify::Status;
            let shown = match &o.status {
                Status::Proved => "proved".to_string(),
                Status::Failed { counterexample } => {
                    failed = true;
                    let values: Vec<String> = counterexample
                        .iter()
                        .map(|(n, v)| format!("{n} = {v}"))
                        .collect();
                    format!("FAILED, counterexample: {}", values.join(", "))
                }
                Status::Unknown { reason } => format!("unknown: {reason}"),
                Status::Unsupported { reason } => format!("not verified: unsupported {reason}"),
                Status::Pending => "pending".to_string(),
            };
            if json {
                let mut row = serde_json::to_value(o).expect("obligation serializes");
                row["at"] = json!({ "file": f.path, "line": pos.line, "col": pos.col });
                row.as_object_mut().expect("an object").remove("smt");
                rows.push(row);
            } else {
                println!("{at}: `{}` {} `{}` ... {shown}", o.function, o.kind, o.text);
            }
        }
    }
    if json {
        println!(
            "{}",
            json!({ "ok": !failed, "obligations": rows, "cached": hits })
        );
    } else if hits > 0 {
        println!("{hits} of {total} results reused from the cache (`--no-cache` to recompute)");
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// `test "name"` or `property `name``.
fn label(r: &program::TestResult) -> String {
    match r.kind {
        program::TestKind::Test => format!("test {}", writ::token::quote(&r.name)),
        program::TestKind::Property => format!("property `{}`", r.name),
    }
}

fn cases(r: &program::TestResult) -> String {
    match r.kind {
        program::TestKind::Property => format!(" ({} cases)", r.cases),
        program::TestKind::Test => String::new(),
    }
}

/// Every typed hole, with the type it must have and the local values that fit.
fn holes(ctx: &Ctx, path: &str, src: &str, json: bool) -> ExitCode {
    let report = check_file(ctx, path, src);
    let index = LineIndex::new(src);
    if json {
        let holes: Vec<_> = report
            .holes
            .iter()
            .map(|h| {
                let pos = index.position(h.span.lo);
                json!({
                    "name": h.name,
                    "line": pos.line,
                    "col": pos.col,
                    "bytes": [h.span.lo, h.span.hi],
                    "expected": h.expected,
                    "candidates": h.candidates,
                })
            })
            .collect();
        println!("{}", json!({ "file": path, "holes": holes }));
    } else {
        for h in &report.holes {
            let pos = index.position(h.span.lo);
            let name = h
                .name
                .as_deref()
                .map_or("?".to_string(), |n| format!("?{n}"));
            let fits = if h.candidates.is_empty() {
                String::new()
            } else {
                format!("  (in scope: {})", h.candidates.join(", "))
            };
            println!(
                "{path}:{}:{} {name}: {}{fits}",
                pos.line, pos.col, h.expected
            );
        }
    }
    if !report.is_ok() {
        print_diagnostics(path, src, &report.diagnostics, report.truncated);
    }
    exit_for(&report.diagnostics, false)
}

/// The capabilities each function receives: all the effects it can have.
fn caps(ctx: &Ctx, path: &str, src: &str, json: bool) -> ExitCode {
    let report = check_file(ctx, path, src);
    if json {
        println!("{}", json!({ "file": path, "functions": report.caps }));
    } else {
        for f in &report.caps {
            let list: Vec<String> = f
                .capabilities
                .iter()
                .map(|c| {
                    let to = if c.passed_to.is_empty() {
                        String::new()
                    } else {
                        format!(" (passed to {})", c.passed_to.join(", "))
                    };
                    format!("{}: {}{to}", c.param, c.ty)
                })
                .collect();
            let shown = if list.is_empty() {
                "pure".to_string()
            } else {
                list.join(", ")
            };
            println!("{}: {shown}", f.name);
        }
    }
    if !report.is_ok() {
        print_diagnostics(path, src, &report.diagnostics, report.truncated);
    }
    exit_for(&report.diagnostics, false)
}

fn tokens(src: &str, json: bool) -> ExitCode {
    let lexed = lex(src);
    let index = LineIndex::new(src);
    if json {
        let tokens: Vec<_> = lexed
            .tokens
            .iter()
            .map(|t| {
                let pos = index.position(t.span.lo);
                json!({ "kind": t.kind.name(), "text": t.kind.text(), "line": pos.line, "col": pos.col })
            })
            .collect();
        println!("{}", json!({ "tokens": tokens }));
    } else {
        for t in &lexed.tokens {
            let pos = index.position(t.span.lo);
            println!(
                "{:>4}:{:<3} {:<8} {}",
                pos.line,
                pos.col,
                t.kind.name(),
                t.kind.text()
            );
        }
    }
    print_diagnostics("<input>", src, &lexed.diagnostics, false);
    exit_for(&lexed.diagnostics, false)
}

fn fmt(path: &str, src: &str, check: bool, write: bool) -> ExitCode {
    let parsed = parse(src);
    if !parsed.is_ok() {
        eprintln!("refusing to format a file with errors:");
        print_diagnostics(path, src, &parsed.diagnostics, parsed.truncated);
        return ExitCode::from(1);
    }
    let formatted = format_module(&parsed.module);
    if check {
        if formatted == src {
            return ExitCode::SUCCESS;
        }
        eprintln!("{path}: not in canonical form");
        return ExitCode::from(1);
    }
    if write && path != "-" {
        if let Err(e) = std::fs::write(path, &formatted) {
            eprintln!("error: cannot write {path}: {e}");
            return ExitCode::from(2);
        }
    } else {
        print!("{formatted}");
    }
    ExitCode::SUCCESS
}

fn fix(ctx: &Ctx, path: &str, src: &str, write: bool, deny: bool) -> ExitCode {
    let report = check_file(ctx, path, src);
    let outcome = apply_fixes_counted(src, &report.diagnostics);
    let fixed = outcome.text;
    if write && path != "-" {
        if let Err(e) = std::fs::write(path, &fixed) {
            eprintln!("error: cannot write {path}: {e}");
            return ExitCode::from(2);
        }
    } else {
        print!("{fixed}");
    }
    if outcome.skipped > 0 {
        eprintln!(
            "{} fixes skipped (overlapping); run `writ fix` again to apply them",
            outcome.skipped
        );
    }
    if report.truncated {
        eprintln!("{}", truncation_note());
    }
    let remaining = check_file(ctx, path, &fixed).diagnostics;
    if let Some(summary) = summary(&remaining) {
        eprintln!("{summary} left after applying fixes");
    }
    exit_for(&remaining, deny)
}

/// The reports `writ query` searches, and the index of the queried file when
/// `path` is a file: a directory is a source root; a file is checked within
/// `--root` when given, otherwise on its own.
fn query_reports(
    root: Option<&str>,
    path: &str,
) -> Result<(Vec<FileReport>, Option<usize>), String> {
    let read_root = |dir: &str| {
        program::load_dir(Path::new(dir)).map_err(|e| format!("cannot read {dir}: {e}"))
    };
    if Path::new(path).is_dir() {
        return Ok((program::check(read_root(path)?), None));
    }
    if let Some(root) = root {
        let reports = program::check(read_root(root)?);
        let wanted = Path::new(path)
            .canonicalize()
            .map_err(|e| format!("cannot read {path}: {e}"))?;
        let file = reports
            .iter()
            .position(|r| !r.is_std && Path::new(&r.path).canonicalize().is_ok_and(|p| p == wanted))
            .ok_or(format!("{path} is not under the source root {root}"))?;
        return Ok((reports, Some(file)));
    }
    let src = read_source(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let file = SourceFile {
        module: program::module_name_of_file(Path::new(path)),
        path: path.to_string(),
        src,
    };
    Ok((program::check(vec![file]), Some(0)))
}

/// `LINE:COL` in the queried file, as a byte offset.
fn query_offset(reports: &[FileReport], file: Option<usize>, at: &str) -> Result<usize, String> {
    let file = file.ok_or("`--at` needs a file, not a directory")?;
    let (line, col) = at
        .split_once(':')
        .and_then(|(l, c)| Some((l.parse().ok()?, c.parse().ok()?)))
        .ok_or(format!("`--at` takes LINE:COL, not `{at}`"))?;
    LineIndex::new(&reports[file].src)
        .offset(writ::span::Position { line, col })
        .ok_or(format!("{at} is outside the file"))
}

fn show_location(l: &writ::query::Location) -> String {
    format!("{}:{}:{}", l.file, l.line, l.col)
}

fn query_cmd(
    root: Option<&str>,
    path: &str,
    kind: &str,
    at: Option<&str>,
    name: Option<&str>,
    json: bool,
) -> ExitCode {
    use writ::query;
    let run = || -> Result<serde_json::Value, String> {
        let (reports, file) = query_reports(root, path)?;
        if let Some(r) = reports.iter().find(|r| !r.is_std && !r.is_ok()) {
            print_diagnostics(&r.path, &r.src, &r.diagnostics, r.truncated);
        }
        let offset = at.map(|a| query_offset(&reports, file, a)).transpose()?;
        if kind == "at" {
            let (Some(offset), Some(file)) = (offset, file) else {
                return Err("`writ query <file> at` needs `--at LINE:COL`".to_string());
            };
            let found = query::at(&reports, file, offset);
            if !json {
                if let (Some(e), Some(t)) = (&found.expression, &found.ty) {
                    println!("type: {t}  (of `{e}`)");
                }
                if let (Some(n), Some(t)) = (&found.name, &found.target) {
                    println!("name: {n} -> {t}");
                }
                if let Some(d) = &found.definition {
                    println!("defined at {}", show_location(d));
                }
            }
            return Ok(serde_json::to_value(found).expect("serializes"));
        }
        let targets = match (name, offset, file) {
            (Some(n), _, _) => query::find(&reports, n),
            (None, Some(offset), Some(file)) => query::at(&reports, file, offset)
                .target
                .into_iter()
                .collect(),
            _ => {
                return Err(format!(
                    "`writ query {kind}` needs `--name NAME` or `--at LINE:COL`"
                ));
            }
        };
        if targets.is_empty() {
            return Err(format!(
                "no definition named `{}`",
                name.or(at).unwrap_or("?")
            ));
        }
        let mut out = Vec::new();
        for target in &targets {
            let definition = query::definition(&reports, file.unwrap_or(0), target);
            let found = match kind {
                "refs" => serde_json::to_value(query::uses(&reports, target)),
                "callers" => serde_json::to_value(query::callers(&reports, target)),
                "matches" => serde_json::to_value(query::matches(&reports, target)),
                _ => {
                    return Err(format!(
                        "unknown query `{kind}`: use at, refs, callers or matches"
                    ));
                }
            }
            .expect("serializes");
            if !json {
                let place = definition.as_ref().map(show_location).unwrap_or_default();
                println!("{target}  {place}");
                for item in found.as_array().into_iter().flatten() {
                    let loc: query::Location =
                        serde_json::from_value(item["at"].clone()).expect("a location");
                    let within = item["within"]
                        .as_str()
                        .map(|w| format!("  in {w}"))
                        .unwrap_or_default();
                    let variants = match item.get("variants") {
                        Some(v) => {
                            let names: Vec<&str> = v
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|x| x.as_str())
                                .collect();
                            let rest = if item["catch_all"] == true {
                                " + catch-all"
                            } else {
                                ""
                            };
                            format!("  [{}{rest}]", names.join(", "))
                        }
                        None => String::new(),
                    };
                    println!("    {}{within}{variants}", show_location(&loc));
                }
            }
            out.push(json!({ "target": target, "definition": definition, "results": found }));
        }
        Ok(json!({ "query": kind, "targets": out }))
    };
    match run() {
        Ok(value) => {
            if json {
                println!("{value}");
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    }
}

/// The user's reports of a file or directory, or the reason they cannot be read.
fn review_reports(path: &str) -> Result<Vec<FileReport>, String> {
    let (reports, _) = query_reports(None, path)?;
    let reports: Vec<FileReport> = reports.into_iter().filter(|r| !r.is_std).collect();
    match reports.iter().find(|r| r.resolution.is_none()) {
        Some(r) => Err(format!(
            "{} has syntax errors: run `writ check` first",
            r.path
        )),
        None => Ok(reports),
    }
}

fn doc_cmd(path: &str) -> ExitCode {
    match review_reports(path) {
        Ok(reports) => {
            print!("{}", writ::review::document(&reports));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

fn hash_cmd(path: &str, json: bool) -> ExitCode {
    let reports = match review_reports(path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let decls: Vec<_> = reports
        .iter()
        .flat_map(writ::review::declarations)
        .collect();
    if json {
        println!("{}", json!({ "declarations": decls }));
    } else {
        for d in &decls {
            println!("{}  {} {}", d.hash, d.kind, d.key);
        }
    }
    ExitCode::SUCCESS
}

/// Where `writ diff` reads each version: two paths, or a path and the same
/// path at a git revision.
enum Versions<'a> {
    Paths(&'a str, &'a str),
    Rev(&'a str, &'a str),
}

fn diff_cmd(versions: Versions, json: bool, markdown: bool) -> ExitCode {
    let (old, new) = match versions {
        Versions::Paths(old, new) => (review_reports(old), review_reports(new)),
        Versions::Rev(rev, path) => (rev_reports(rev, path), review_reports(path)),
    };
    let (before, after) = match (old, new) {
        (Ok(b), Ok(a)) => (b, a),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let changes = writ::review::diff(&before, &after);
    if json {
        println!("{}", json!({ "changes": changes }));
    } else if markdown {
        print!("{}", writ::review::markdown(&changes));
    } else {
        print!("{}", writ::review::text(&changes));
    }
    if changes.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// The program at `path` as it was at the git revision `rev`.
fn rev_reports(rev: &str, path: &str) -> Result<Vec<FileReport>, String> {
    let git = |args: &[&str]| -> Result<String, String> {
        let out = std::process::Command::new("git")
            .args(args)
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let dir = Path::new(path).is_dir();
    let listed = git(&["ls-tree", "-r", "--name-only", rev, "--", path])?;
    let mut files = Vec::new();
    for name in listed.lines().filter(|n| n.ends_with(".writ")) {
        let module = if dir {
            let relative = Path::new(name)
                .strip_prefix(path)
                .unwrap_or(Path::new(name));
            let stem = relative.with_extension("");
            stem.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(".")
        } else {
            program::module_name_of_file(Path::new(name))
        };
        let src = git(&["show", &format!("{rev}:./{name}")])?;
        files.push(SourceFile {
            module,
            path: format!("{rev}:{name}"),
            src,
        });
    }
    let reports: Vec<FileReport> = program::check(files)
        .into_iter()
        .filter(|r| !r.is_std)
        .collect();
    match reports.iter().find(|r| r.resolution.is_none()) {
        Some(r) => Err(format!("{} has syntax errors", r.path)),
        None => Ok(reports),
    }
}
