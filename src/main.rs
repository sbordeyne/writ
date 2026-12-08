//! `writ` command-line front end.
//!
//! ```text
//! writ check  <file|-> [--json] [--deny-warnings]
//!                                          report diagnostics; warnings fail only when denied
//! writ parse  <file|-> [--json]           print the AST as JSON
//! writ tokens <file|-> [--json]           print the token stream
//! writ fmt    <file|-> [--check|--write]  print the canonical form
//! writ fix    <file|-> [--write]          apply every machine-applicable fix
//! ```

use serde_json::json;
use std::io::Read;
use std::process::ExitCode;
use writ::diagnostic::{fails, summary};
use writ::{
    Diagnostic, LineIndex, MAX_DIAGNOSTICS, apply_fixes_counted, format_module, lex, parse,
};

const USAGE: &str = "usage: writ <check|parse|tokens|fmt|fix> <file|-> [--json] [--deny-warnings] [--check] [--write]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((command, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if matches!(command.as_str(), "help" | "--help" | "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let flag = |name: &str| rest.iter().any(|a| a == name);
    let files: Vec<&String> = rest.iter().filter(|a| !a.starts_with("--")).collect();
    let [path] = files.as_slice() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let src = match read_source(path) {
        Ok(src) => src,
        Err(e) => {
            eprintln!("error: cannot read {path}: {e}");
            return ExitCode::from(2);
        }
    };
    let json = flag("--json");
    let deny = flag("--deny-warnings");
    match command.as_str() {
        "check" => check(path, &src, json, deny),
        "parse" => parse_cmd(path, &src, json, deny),
        "tokens" => tokens(&src, json),
        "fmt" => fmt(path, &src, flag("--check"), flag("--write")),
        "fix" => fix(path, &src, flag("--write"), deny),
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

fn check(path: &str, src: &str, json: bool, deny: bool) -> ExitCode {
    let parsed = parse(src);
    if json {
        println!(
            "{}",
            diagnostics_json(path, src, &parsed.diagnostics, parsed.truncated, deny)
        );
    } else {
        print_diagnostics(path, src, &parsed.diagnostics, parsed.truncated);
        if !fails(&parsed.diagnostics, deny) {
            println!("{path}: ok");
        }
    }
    exit_for(&parsed.diagnostics, deny)
}

fn parse_cmd(path: &str, src: &str, json: bool, deny: bool) -> ExitCode {
    let parsed = parse(src);
    let ast = serde_json::to_value(&parsed.module).expect("AST serializes");
    if json {
        let mut out = diagnostics_json(path, src, &parsed.diagnostics, parsed.truncated, deny);
        out["ast"] = ast;
        println!(
            "{}",
            serde_json::to_string_pretty(&out).expect("valid JSON")
        );
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&ast).expect("valid JSON")
        );
        print_diagnostics(path, src, &parsed.diagnostics, parsed.truncated);
    }
    exit_for(&parsed.diagnostics, deny)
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

fn fix(path: &str, src: &str, write: bool, deny: bool) -> ExitCode {
    let parsed = parse(src);
    let outcome = apply_fixes_counted(src, &parsed.diagnostics);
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
    if parsed.truncated {
        eprintln!("{}", truncation_note());
    }
    let remaining = parse(&fixed).diagnostics;
    if let Some(summary) = summary(&remaining) {
        eprintln!("{summary} left after applying fixes");
    }
    exit_for(&remaining, deny)
}
