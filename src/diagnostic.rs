//! Structured diagnostics: stable codes, exact spans, expected/found tokens and
//! machine-applicable fixes. Rendered for humans or as JSON for agents.

use crate::span::{LineIndex, Span};
use serde_json::{Map, Value, json};

/// Stable diagnostic codes. Syntax: GRAMMAR.md section 5. Semantic codes:
/// docs/DIAGNOSTICS.md.
pub mod codes {
    pub const UNEXPECTED_CHAR: &str = "E0001";
    pub const UNTERMINATED_STRING: &str = "E0002";
    pub const INVALID_ESCAPE: &str = "E0003";
    pub const MALFORMED_NUMBER: &str = "E0004";
    pub const COMMENT: &str = "E0005";
    pub const FOREIGN_SYNTAX: &str = "E0006";
    pub const INVALID_IDENT: &str = "E0007";
    pub const FSTRING: &str = "E0008";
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
    pub const DUPLICATE_DECREASES: &str = "E0112";
    pub const UNKNOWN_NAME: &str = "E0200";
    pub const SHADOWING: &str = "E0201";
    pub const UNKNOWN_TYPE: &str = "E0202";
    pub const IMPORT_CONFLICT: &str = "E0203";
    pub const UNKNOWN_MODULE: &str = "E0204";
    pub const DUPLICATE_DEFINITION: &str = "E0205";
    pub const CAPTURED_ASSIGNMENT: &str = "E0206";
    pub const TYPE_MISMATCH: &str = "E0300";
    pub const UNKNOWN_FIELD: &str = "E0301";
    pub const MISSING_FIELDS: &str = "E0302";
    pub const NON_EXHAUSTIVE: &str = "E0303";
    pub const ARITY: &str = "E0304";
    pub const ARG_LABEL: &str = "E0305";
    pub const BAD_TRY: &str = "E0306";
    pub const NO_METHOD: &str = "E0307";
    pub const BAD_OPERAND: &str = "E0308";
    pub const IMMUTABLE: &str = "E0309";
    pub const MISSING_METHODS: &str = "E0310";
    pub const EXTRA_METHOD: &str = "E0311";
    pub const NOT_CALLABLE: &str = "E0312";
    pub const UNSATISFIED_BOUND: &str = "E0313";
    pub const CANNOT_INFER: &str = "E0314";
    pub const SELF_INTERFACE_VALUE: &str = "E0315";
    pub const NUM_IMPL: &str = "E0316";
    pub const BAD_ATTRIBUTE: &str = "E0317";
    pub const CAPABILITY_STORED: &str = "E0400";
    pub const CAPABILITY_IMPL: &str = "E0401";
    pub const ENTRY_PARAM: &str = "E0402";
    pub const ENTRY_RETURN: &str = "E0403";
    pub const TEST_ONLY: &str = "E0404";
    pub const LIST_LOOP_ITEM: &str = "E0500";
    pub const NOT_COMPILED: &str = "E0600";
    pub const UNUSED_IMPORT: &str = "W0200";
    pub const UNUSED_VARIABLE: &str = "W0201";
    pub const UNUSED_RESULT: &str = "W0202";
    pub const UNREACHABLE_ARM: &str = "W0300";
    pub const UNUSED_CAPABILITY: &str = "W0400";
    pub const REFUTED: &str = "W0500";
}

/// True if `diagnostics` should fail a check: any error, or any warning when
/// warnings are denied.
pub fn fails(diagnostics: &[Diagnostic], deny_warnings: bool) -> bool {
    diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error || deny_warnings)
}

/// "2 errors, 1 warning", or `None` when there is nothing to report.
pub fn summary(diagnostics: &[Diagnostic]) -> Option<String> {
    let errors = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warnings = diagnostics.len() - errors;
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    match (errors, warnings) {
        (0, 0) => None,
        (e, 0) => Some(plural(e, "error")),
        (0, w) => Some(plural(w, "warning")),
        (e, w) => Some(format!("{}, {}", plural(e, "error"), plural(w, "warning"))),
    }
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

/// How serious a diagnostic is. Errors fail `writ check`; warnings only do
/// with `--deny-warnings`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Warning,
    Error,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: Severity,
    pub message: String,
    pub span: Span,
    pub expected: Vec<String>,
    pub found: Option<String>,
    pub help: Option<String>,
    pub fix: Option<Fix>,
}

impl Diagnostic {
    pub fn error(code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Error, code, span, message)
    }

    pub fn warning(code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Warning, code, span, message)
    }

    fn new(severity: Severity, code: &'static str, span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            code,
            severity,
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
        obj.insert("severity".into(), json!(self.severity.as_str()));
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

        let mut out = format!(
            "{}[{}]: {}\n",
            self.severity.as_str(),
            self.code,
            self.message
        );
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

/// Result of applying fixes: the new text and how many fixes were left out.
#[derive(Clone, Debug, PartialEq)]
pub struct FixOutcome {
    pub text: String,
    pub applied: usize,
    /// Fixes skipped because an edit overlapped an edit of an earlier fix.
    /// Running the fixer again usually applies them.
    pub skipped: usize,
}

/// Applies the fixes of `diagnostics` to `src`. Overlapping edits are skipped.
pub fn apply_fixes(src: &str, diagnostics: &[Diagnostic]) -> String {
    apply_fixes_counted(src, diagnostics).text
}

/// Like `apply_fixes`, and says how many fixes were skipped. A fix is applied
/// whole or not at all, so a skipped fix never leaves half its edits behind.
pub fn apply_fixes_counted(src: &str, diagnostics: &[Diagnostic]) -> FixOutcome {
    let mut accepted: Vec<&Edit> = Vec::new();
    let (mut applied, mut skipped) = (0, 0);
    for fix in diagnostics.iter().filter_map(|d| d.fix.as_ref()) {
        let mut new_edits = Vec::new();
        let mut conflict = false;
        for edit in &fix.edits {
            match accepted.iter().find(|a| overlaps(a.span, edit.span)) {
                // Two diagnostics can propose the very same edit (a linked end label).
                Some(a) if *a == edit => {}
                Some(_) => conflict = true,
                None => new_edits.push(edit),
            }
        }
        if conflict {
            skipped += 1;
        } else {
            applied += 1;
            accepted.extend(new_edits);
        }
    }
    accepted.sort_by_key(|e| (e.span.lo, e.span.hi));
    let mut text = String::with_capacity(src.len());
    let mut cursor = 0;
    for edit in accepted {
        text.push_str(&src[cursor..edit.span.lo]);
        text.push_str(&edit.replacement);
        cursor = edit.span.hi;
    }
    text.push_str(&src[cursor..]);
    FixOutcome {
        text,
        applied,
        skipped,
    }
}

/// True if two edits touch the same text. Insertions at the boundary of a
/// replacement do not overlap it; two insertions at the same point do.
fn overlaps(a: Span, b: Span) -> bool {
    if a.lo == a.hi && b.lo == b.hi {
        return a.lo == b.lo;
    }
    a.lo < b.hi && b.lo < a.hi
}
