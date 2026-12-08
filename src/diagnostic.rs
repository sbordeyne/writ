//! Structured diagnostics: stable codes, exact spans, expected/found tokens and
//! machine-applicable fixes. Rendered for humans or as JSON for agents.

use crate::span::{LineIndex, Span};
use serde_json::{Map, Value, json};

/// Stable diagnostic codes. See GRAMMAR.md section 5.
pub mod codes {
    pub const UNEXPECTED_CHAR: &str = "E0001";
    pub const UNTERMINATED_STRING: &str = "E0002";
    pub const INVALID_ESCAPE: &str = "E0003";
    pub const MALFORMED_NUMBER: &str = "E0004";
    pub const COMMENT: &str = "E0005";
    pub const FOREIGN_SYNTAX: &str = "E0006";
    pub const INVALID_IDENT: &str = "E0007";
    pub const UNEXPECTED_TOKEN: &str = "E0100";
    pub const END_LABEL: &str = "E0101";
    pub const POSITIONAL_ARG: &str = "E0102";
    pub const MIXED_LOGIC: &str = "E0103";
    pub const NON_ASSOCIATIVE: &str = "E0104";
    pub const ASSIGN_TARGET: &str = "E0105";
    pub const NAMING: &str = "E0106";
    pub const MISSING_INTENT: &str = "E0107";
    pub const DUPLICATE_INTENT: &str = "E0108";
    pub const SELF_PARAM: &str = "E0109";
    pub const MISPLACED: &str = "E0110";
    pub const MISSING_TYPE: &str = "E0111";
}

/// A single text replacement.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub span: Span,
    pub replacement: String,
}

/// A machine-applicable fix: apply all edits to resolve the diagnostic.
#[derive(Clone, Debug, PartialEq)]
pub struct Fix {
    pub message: String,
    pub edits: Vec<Edit>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub message: String,
    pub span: Span,
    pub expected: Vec<String>,
    pub found: Option<String>,
    pub help: Option<String>,
    pub fix: Option<Fix>,
}

impl Diagnostic {
    pub fn error(code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            code,
            message: message.into(),
            span,
            expected: Vec::new(),
            found: None,
            help: None,
            fix: None,
        }
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    pub fn with_expected(mut self, expected: Vec<String>, found: String) -> Self {
        self.expected = expected;
        self.found = Some(found);
        self
    }

    pub fn with_fix(mut self, message: impl Into<String>, edits: Vec<Edit>) -> Self {
        self.fix = Some(Fix {
            message: message.into(),
            edits,
        });
        self
    }

    /// Shortcut for a fix made of a single replacement.
    pub fn with_replacement(
        self,
        span: Span,
        replacement: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        let edit = Edit {
            span,
            replacement: replacement.into(),
        };
        self.with_fix(message, vec![edit])
    }

    /// JSON form, with both byte offsets and 1-based line/column positions.
    pub fn to_json(&self, index: &LineIndex) -> Value {
        let mut obj = Map::new();
        obj.insert("code".into(), json!(self.code));
        obj.insert("severity".into(), json!("error"));
        obj.insert("message".into(), json!(self.message));
        obj.insert("span".into(), span_json(self.span, index));
        if !self.expected.is_empty() {
            obj.insert("expected".into(), json!(self.expected));
        }
        if let Some(found) = &self.found {
            obj.insert("found".into(), json!(found));
        }
        if let Some(help) = &self.help {
            obj.insert("help".into(), json!(help));
        }
        if let Some(fix) = &self.fix {
            let edits: Vec<Value> = fix
                .edits
                .iter()
                .map(|e| json!({ "span": span_json(e.span, index), "replacement": e.replacement }))
                .collect();
            obj.insert(
                "fix".into(),
                json!({ "message": fix.message, "edits": edits }),
            );
        }
        Value::Object(obj)
    }

    /// Human-readable rendering with a source excerpt.
    pub fn render(&self, index: &LineIndex, file: &str) -> String {
        let start = index.position(self.span.lo);
        let end = index.position(self.span.hi);
        let line_no = start.line.to_string();
        let pad = " ".repeat(line_no.len());
        let text = index.line_text(start.line);
        let width = if end.line == start.line {
            end.col.saturating_sub(start.col).max(1)
        } else {
            text.chars().count().saturating_sub(start.col - 1).max(1)
        };

        let mut out = format!("error[{}]: {}\n", self.code, self.message);
        out += &format!("{pad}--> {file}:{}:{}\n", start.line, start.col);
        out += &format!("{pad} |\n");
        out += &format!("{line_no} | {text}\n");
        out += &format!(
            "{pad} | {}{}\n",
            " ".repeat(start.col - 1),
            "^".repeat(width)
        );
        if let Some(help) = &self.help {
            out += &format!("{pad} = help: {help}\n");
        }
        if let Some(fix) = &self.fix {
            out += &format!("{pad} = fix: {}\n", fix.message);
        }
        out
    }
}

fn span_json(span: Span, index: &LineIndex) -> Value {
    let start = index.position(span.lo);
    let end = index.position(span.hi);
    json!({
        "start": { "line": start.line, "col": start.col },
        "end": { "line": end.line, "col": end.col },
        "bytes": [span.lo, span.hi],
    })
}

/// Applies the fixes of `diagnostics` to `src`. Overlapping edits are skipped.
pub fn apply_fixes(src: &str, diagnostics: &[Diagnostic]) -> String {
    let mut edits: Vec<&Edit> = diagnostics
        .iter()
        .filter_map(|d| d.fix.as_ref())
        .flat_map(|f| f.edits.iter())
        .collect();
    edits.sort_by_key(|e| (e.span.lo, e.span.hi));
    let mut out = String::with_capacity(src.len());
    let mut cursor = 0;
    for edit in edits {
        if edit.span.lo < cursor {
            continue;
        }
        out.push_str(&src[cursor..edit.span.lo]);
        out.push_str(&edit.replacement);
        cursor = edit.span.hi;
    }
    out.push_str(&src[cursor..]);
    out
}
