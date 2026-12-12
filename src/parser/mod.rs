//! Recursive-descent parser with error recovery.
//!
//! The parser never stops at the first error: it records a diagnostic, skips to
//! a synchronisation point (next line or next top-level declaration) and goes on,
//! so an agent gets every problem in the file from a single run.

mod decl;
mod expr;
pub(crate) use expr::unlabelled_args;
mod pattern;
mod ty;

use crate::ast::{Ident, Module};
use crate::diagnostic::{Diagnostic, codes};
use crate::lexer::lex;
use crate::naming;
use crate::span::Span;
use crate::token::{Kw, Token, TokenKind};

#[derive(Clone)]
pub struct ParseResult {
    pub module: Module,
    pub diagnostics: Vec<Diagnostic>,
    /// True if diagnostics were dropped because the file hit `MAX_DIAGNOSTICS`.
    pub truncated: bool,
}

impl ParseResult {
    /// True if there are no errors. Warnings do not count.
    pub fn is_ok(&self) -> bool {
        !crate::diagnostic::fails(&self.diagnostics, false)
    }
}

/// Parses a whole file.
pub fn parse(src: &str) -> ParseResult {
    let lexed = lex(src);
    let mut parser = Parser {
        src,
        toks: lexed.tokens,
        pos: 0,
        newline_modes: Vec::new(),
        diags: lexed.diagnostics,
        orphan_ends: Vec::new(),
        last_span: Span::at(0),
        truncated: false,
    };
    let module = parser.parse_module();
    let mut diagnostics = parser.diags;
    let mut truncated = parser.truncated;
    diagnostics.sort_by_key(|d| d.span.lo);
    if diagnostics.len() > MAX_DIAGNOSTICS {
        diagnostics.truncate(MAX_DIAGNOSTICS);
        truncated = true;
    }
    ParseResult {
        module,
        diagnostics,
        truncated,
    }
}

/// Marker meaning "a diagnostic has been recorded; unwind to a recovery point".
#[derive(Debug)]
pub(crate) struct Reported;

pub(crate) type PResult<T> = Result<T, Reported>;

/// Beyond this many, diagnostics are dropped and `ParseResult::truncated` is set.
pub const MAX_DIAGNOSTICS: usize = 100;

pub(crate) struct Parser<'a> {
    src: &'a str,
    toks: Vec<Token>,
    pos: usize,
    /// Stack of "are newlines significant here?" flags. Delimited lists push
    /// `false`, blocks push `true`. Empty means significant (top level).
    newline_modes: Vec<bool>,
    diags: Vec<Diagnostic>,
    /// Labels of constructs whose header failed to parse (`"if"`, `"while"`...).
    /// Their `end` (and `else` / `case`) lines are skipped instead of closing
    /// the enclosing block, which prevents cascades of follow-up errors.
    orphan_ends: Vec<&'static str>,
    last_span: Span,
    truncated: bool,
}

impl<'a> Parser<'a> {
    /// A parser over `toks`, a slice of `src` lexed on its own (an f-string
    /// interpolation). Newlines are insignificant, as in any delimited list.
    pub(crate) fn sub(src: &'a str, toks: Vec<Token>, at: usize) -> Self {
        Parser {
            src,
            toks,
            pos: 0,
            newline_modes: vec![false],
            diags: Vec::new(),
            orphan_ends: Vec::new(),
            last_span: Span::at(at),
            truncated: false,
        }
    }

    // ------------------------------------------------------------ cursor

    fn newlines_significant(&self) -> bool {
        self.newline_modes.last().copied().unwrap_or(true)
    }

    fn skip_index(&self, mut i: usize) -> usize {
        if !self.newlines_significant() {
            while self.toks[i].kind == TokenKind::Newline {
                i += 1;
            }
        }
        i
    }

    pub(crate) fn peek(&self) -> &Token {
        &self.toks[self.skip_index(self.pos)]
    }

    pub(crate) fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    /// Kind of the token `n` positions ahead (0 = next).
    pub(crate) fn peek_nth(&self, n: usize) -> &TokenKind {
        let mut i = self.skip_index(self.pos);
        for _ in 0..n {
            if self.toks[i].kind == TokenKind::Eof {
                break;
            }
            i = self.skip_index(i + 1);
        }
        &self.toks[i].kind
    }

    pub(crate) fn peek_kw(&self) -> Option<Kw> {
        match self.peek_kind() {
            TokenKind::Kw(k) => Some(*k),
            _ => None,
        }
    }

    pub(crate) fn bump(&mut self) -> Token {
        let i = self.skip_index(self.pos);
        let tok = self.toks[i].clone();
        self.pos = if tok.kind == TokenKind::Eof { i } else { i + 1 };
        self.last_span = tok.span;
        tok
    }

    pub(crate) fn at(&self, kind: &TokenKind) -> bool {
        self.peek_kind() == kind
    }

    pub(crate) fn at_kw(&self, kw: Kw) -> bool {
        self.peek_kw() == Some(kw)
    }

    pub(crate) fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    pub(crate) fn eat_kw(&mut self, kw: Kw) -> bool {
        if self.at_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }

    pub(crate) fn expect(&mut self, kind: &TokenKind) -> PResult<Token> {
        if self.at(kind) {
            Ok(self.bump())
        } else {
            Err(self.unexpected(&[kind.describe()]))
        }
    }

    pub(crate) fn expect_kw(&mut self, kw: Kw) -> PResult<Token> {
        if self.at_kw(kw) {
            Ok(self.bump())
        } else {
            Err(self.unexpected(&[format!("`{}`", kw.as_str())]))
        }
    }

    /// Expects the `>` that closes a generic list. A `>=` there (`List<Int>= x`)
    /// is split into `>` and `=`, since the lexer cannot know it closes a list.
    pub(crate) fn expect_generic_close(&mut self) -> PResult<Token> {
        if self.at(&TokenKind::Ge) {
            let i = self.skip_index(self.pos);
            let span = self.toks[i].span;
            self.toks[i] = Token {
                kind: TokenKind::Gt,
                span: Span::new(span.lo, span.lo + 1),
            };
            let eq = Token {
                kind: TokenKind::Eq,
                span: Span::new(span.lo + 1, span.hi),
            };
            self.toks.insert(i + 1, eq);
        }
        self.expect(&TokenKind::Gt)
    }

    /// Skips newline tokens regardless of the current mode.
    pub(crate) fn skip_newlines(&mut self) {
        while self.toks[self.pos].kind == TokenKind::Newline {
            self.pos += 1;
        }
    }

    /// The next non-newline token kind, without consuming anything.
    pub(crate) fn peek_past_newlines(&self) -> &TokenKind {
        let mut i = self.pos;
        while self.toks[i].kind == TokenKind::Newline {
            i += 1;
        }
        &self.toks[i].kind
    }

    pub(crate) fn with_newlines<T>(
        &mut self,
        significant: bool,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        self.newline_modes.push(significant);
        let result = f(self);
        self.newline_modes.pop();
        result
    }

    /// Span from `start` to the end of the last consumed token.
    pub(crate) fn span_from(&self, start: Span) -> Span {
        start.to(self.last_span)
    }

    fn at_line_start(&self, tok: &Token) -> bool {
        tok.span.lo == 0 || self.src[..tok.span.lo].ends_with('\n')
    }

    // ------------------------------------------------------------ diagnostics

    pub(crate) fn report(&mut self, d: Diagnostic) -> Reported {
        if self.diags.len() < MAX_DIAGNOSTICS {
            self.diags.push(d);
        } else {
            self.truncated = true;
        }
        Reported
    }

    pub(crate) fn unexpected(&mut self, expected: &[String]) -> Reported {
        let tok = self.peek().clone();
        let found = tok.kind.describe();
        let message = format!("expected {}, found {found}", join_expected(expected));
        let d = Diagnostic::error(codes::UNEXPECTED_TOKEN, tok.span, message)
            .with_expected(expected.to_vec(), found);
        self.report(d)
    }

    // ------------------------------------------------------------ identifiers

    pub(crate) fn expect_ident(&mut self, what: &str) -> PResult<Ident> {
        match self.peek_kind().clone() {
            TokenKind::Ident(name) => {
                let tok = self.bump();
                Ok(Ident {
                    name,
                    span: tok.span,
                })
            }
            TokenKind::Kw(kw) => {
                let tok = self.peek().clone();
                let d = Diagnostic::error(
                    codes::UNEXPECTED_TOKEN,
                    tok.span,
                    format!("expected {what}, found keyword `{}`", kw.as_str()),
                )
                .with_expected(vec![what.to_string()], tok.kind.describe())
                .with_help(format!(
                    "`{}` is a reserved keyword and cannot be used as a name",
                    kw.as_str()
                ));
                Err(self.report(d))
            }
            _ => Err(self.unexpected(&[what.to_string()])),
        }
    }

    /// Expects a `lower_snake_case` identifier (values, functions, fields).
    pub(crate) fn expect_lower(&mut self, what: &str) -> PResult<Ident> {
        let id = self.expect_ident(what)?;
        self.check_lower(&id, what);
        Ok(id)
    }

    /// Expects an `UpperCamelCase` identifier (types, variants).
    pub(crate) fn expect_upper(&mut self, what: &str) -> PResult<Ident> {
        let id = self.expect_ident(what)?;
        self.check_upper(&id, what);
        Ok(id)
    }

    pub(crate) fn check_lower(&mut self, id: &Ident, what: &str) {
        if id.name.starts_with('_') || naming::is_lower_snake(&id.name) {
            return;
        }
        let fixed = naming::to_lower_snake(&id.name);
        let mut d = Diagnostic::error(
            codes::NAMING,
            id.span,
            format!("{} `{}` must be lower_snake_case", noun(what), id.name),
        )
        .with_help("values, functions, parameters and fields are lower_snake_case; types and variants are UpperCamelCase");
        if naming::is_lower_snake(&fixed) && Kw::from_ident(&fixed).is_none() {
            d = d.with_replacement(
                id.span,
                fixed.clone(),
                format!("rename to `{fixed}` (and update its uses)"),
            );
        }
        self.report(d);
    }

    pub(crate) fn check_upper(&mut self, id: &Ident, what: &str) {
        if id.name.starts_with('_') || naming::is_upper_camel(&id.name) {
            return;
        }
        let fixed = naming::to_upper_camel(&id.name);
        let mut d = Diagnostic::error(
            codes::NAMING,
            id.span,
            format!("{} `{}` must be UpperCamelCase", noun(what), id.name),
        )
        .with_help(
            "types, variants and interfaces are UpperCamelCase; values are lower_snake_case",
        );
        if naming::is_upper_camel(&fixed) {
            d = d.with_replacement(
                id.span,
                fixed.clone(),
                format!("rename to `{fixed}` (and update its uses)"),
            );
        }
        self.report(d);
    }

    pub(crate) fn expect_string(&mut self, what: &str) -> PResult<(String, Span)> {
        match self.peek_kind().clone() {
            TokenKind::Str(s) => {
                let tok = self.bump();
                Ok((s, tok.span))
            }
            _ => Err(self.unexpected(&[what.to_string()])),
        }
    }

    // ------------------------------------------------------------ block ends

    /// Expects `end <label>`. A wrong or missing label is reported with a fix
    /// but does not abort parsing.
    pub(crate) fn expect_end(&mut self, label: &str) -> PResult<()> {
        self.expect_end_label(label).map(|_| ())
    }

    /// Like `expect_end` for a declaration named `name`. If `name` breaks the
    /// naming convention, the rename fix is extended to the `end` label so that
    /// applying it keeps the two in sync.
    pub(crate) fn expect_decl_end(&mut self, name: &Ident) -> PResult<()> {
        let label = self.expect_end_label(&name.name)?;
        if let Some((span, text)) = label
            && text == name.name
            && let Some(d) = self
                .diags
                .iter_mut()
                .find(|d| d.code == codes::NAMING && d.span == name.span)
            && let Some(fix) = &mut d.fix
        {
            let replacement = fix.edits[0].replacement.clone();
            fix.edits
                .push(crate::diagnostic::Edit { span, replacement });
        }
        Ok(())
    }

    /// Returns the label token's span and text, if there was one.
    fn expect_end_label(&mut self, label: &str) -> PResult<Option<(Span, String)>> {
        let end_tok = self.expect_kw(Kw::End)?;
        let found = match self.peek_kind() {
            TokenKind::Ident(s) => Some(s.clone()),
            TokenKind::Kw(k) => Some(k.as_str().to_string()),
            _ => None,
        };
        match found {
            Some(text) => {
                let tok = self.bump();
                let matches_renamed =
                    text == naming::to_lower_snake(label) || text == naming::to_upper_camel(label);
                if text != label && !matches_renamed {
                    let d = Diagnostic::error(
                        codes::END_LABEL,
                        tok.span,
                        format!("`end {text}` does not close `{label}`"),
                    )
                    .with_help(format!("the innermost open block is `{label}`; every `end` names the block it closes"))
                    .with_replacement(tok.span, label, format!("replace with `{label}`"));
                    self.report(d);
                }
                Ok(Some((tok.span, text)))
            }
            None => {
                let d = Diagnostic::error(
                    codes::END_LABEL,
                    end_tok.span,
                    format!("`end` must be followed by `{label}`"),
                )
                .with_help("every `end` names the block it closes")
                .with_fix(
                    format!("insert `{label}`"),
                    vec![crate::diagnostic::Edit {
                        span: Span::at(end_tok.span.hi),
                        replacement: format!(" {label}"),
                    }],
                );
                self.report(d);
                Ok(None)
            }
        }
    }

    // ------------------------------------------------------------ recovery

    /// Skips to the end of the current line, stopping before an `end` so that
    /// the enclosing block can still be closed.
    pub(crate) fn recover_line(&mut self) {
        while !matches!(
            self.toks[self.pos].kind,
            TokenKind::Newline | TokenKind::Eof | TokenKind::Kw(Kw::End)
        ) {
            self.pos += 1;
        }
    }

    /// If `kw` appears later on the current line, jumps just past it.
    pub(crate) fn sync_past_on_line(&mut self, kw: Kw) -> bool {
        let mut i = self.pos;
        loop {
            match &self.toks[i].kind {
                TokenKind::Newline | TokenKind::Eof => return false,
                TokenKind::Kw(k) if *k == kw => {
                    self.last_span = self.toks[i].span;
                    self.pos = i + 1;
                    return true;
                }
                _ => i += 1,
            }
        }
    }

    /// Skips to the next line that starts, at column 1, with a declaration keyword.
    fn recover_to_decl(&mut self) {
        loop {
            match self.toks[self.pos].kind {
                TokenKind::Eof => return,
                TokenKind::Newline => {
                    self.pos += 1;
                    let next = &self.toks[self.pos];
                    if starts_decl(&next.kind) && self.at_line_start(next) {
                        return;
                    }
                }
                _ => self.pos += 1,
            }
        }
    }

    // ------------------------------------------------------------ module

    fn parse_module(&mut self) -> Module {
        let mut uses = Vec::new();
        let mut decls = Vec::new();
        loop {
            self.skip_newlines();
            if self.at(&TokenKind::Eof) {
                break;
            }
            let before = self.pos;
            let result = if self.at_kw(Kw::Use) {
                self.parse_use().map(|u| uses.push(u))
            } else {
                self.parse_decl().map(|d| decls.push(d))
            };
            match result {
                Ok(()) => {
                    if !matches!(self.peek_kind(), TokenKind::Newline | TokenKind::Eof) {
                        self.unexpected(&["newline".to_string()]);
                        self.recover_to_decl();
                    }
                }
                Err(Reported) => self.recover_to_decl(),
            }
            if self.pos == before && self.toks[self.pos].kind != TokenKind::Eof {
                self.pos += 1;
            }
        }
        Module { uses, decls }
    }
}

fn starts_decl(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Kw(
            Kw::Pub
                | Kw::Extern
                | Kw::Fn
                | Kw::Record
                | Kw::Enum
                | Kw::Type
                | Kw::Const
                | Kw::Interface
                | Kw::Impl
                | Kw::Test
                | Kw::Use
        )
    )
}

/// "a function name" -> "function name"
fn noun(what: &str) -> &str {
    what.strip_prefix("a ")
        .or_else(|| what.strip_prefix("an "))
        .unwrap_or(what)
}

fn join_expected(expected: &[String]) -> String {
    match expected {
        [] => "something else".to_string(),
        [one] => one.clone(),
        [a, b] => format!("{a} or {b}"),
        many => format!("one of {}", many.join(", ")),
    }
}
