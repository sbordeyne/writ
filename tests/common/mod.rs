#![allow(dead_code)]

pub mod fuzz;

use serde_json::Value;
use writ::ast::Module;
use writ::{LineIndex, parse};

/// Parses `src`, panicking with rendered diagnostics if there are any.
pub fn parse_ok(src: &str) -> Module {
    let parsed = parse(src);
    if !parsed.diagnostics.is_empty() {
        let index = LineIndex::new(src);
        let rendered: Vec<String> = parsed
            .diagnostics
            .iter()
            .map(|d| d.render(&index, "<test>"))
            .collect();
        panic!(
            "unexpected diagnostics:\n{}\nsource:\n{src}",
            rendered.join("\n")
        );
    }
    parsed.module
}

/// Diagnostic codes produced for `src`, in source order.
pub fn codes(src: &str) -> Vec<&'static str> {
    parse(src).diagnostics.iter().map(|d| d.code).collect()
}

/// The AST as JSON with every span removed, for structural comparison.
pub fn shape(module: &Module) -> Value {
    let mut value = serde_json::to_value(module).expect("AST serializes");
    strip_spans(&mut value);
    value
}

fn strip_spans(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let is_span = map.len() == 2 && map.contains_key("lo") && map.contains_key("hi");
            if is_span {
                *value = Value::Null;
                return;
            }
            map.remove("span");
            for v in map.values_mut() {
                strip_spans(v);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_spans),
        _ => {}
    }
}

/// Wraps statements in a function so expression-level tests stay short.
pub fn in_fn(body: &str) -> String {
    let indented: Vec<String> = body.lines().map(|l| format!("    {l}")).collect();
    format!("fn t() -> Int\ndo\n{}\nend t\n", indented.join("\n"))
}
