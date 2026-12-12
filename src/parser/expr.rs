//! Blocks, statements and expressions.

use super::{PResult, Parser, Reported};
use crate::ast::*;
use crate::diagnostic::{Diagnostic, codes};
use crate::lexer::lex;
use crate::naming::starts_upper;
use crate::span::Span;
use crate::token::{FPart, Kw, TokenKind};

impl<'a> Parser<'a> {
    // ------------------------------------------------------------ blocks

    /// Parses statements until one of `terminators` (or end of file). Never
    /// fails: a broken statement is reported and skipped up to the next line.
    pub(crate) fn parse_block(&mut self, terminators: &[Kw]) -> Block {
        let orphans_at_entry = self.orphan_ends.len();
        let block = self.with_newlines(true, |p| {
            let mut stmts: Vec<Stmt> = Vec::new();
            loop {
                p.skip_newlines();
                if p.at(&TokenKind::Eof) {
                    break;
                }
                if p.skip_orphan(terminators) {
                    continue;
                }
                if p.peek_kw().is_some_and(|k| terminators.contains(&k)) {
                    break;
                }
                let before = p.pos;
                match p.parse_stmt() {
                    Ok(stmt) => {
                        stmts.push(stmt);
                        let at_end = matches!(p.peek_kind(), TokenKind::Newline | TokenKind::Eof)
                            || p.peek_kw().is_some_and(|k| terminators.contains(&k));
                        if !at_end {
                            let mut expected = vec!["newline".to_string()];
                            expected
                                .extend(terminators.iter().map(|k| format!("`{}`", k.as_str())));
                            p.unexpected(&expected);
                            p.recover_line();
                        }
                    }
                    Err(Reported) => p.recover_line(),
                }
                if p.pos == before {
                    p.bump();
                }
            }
            let span = match (stmts.first(), stmts.last()) {
                (Some(first), Some(last)) => first.span.to(last.span),
                _ => Span::at(p.peek().span.lo),
            };
            Block { stmts, span }
        });
        self.orphan_ends.truncate(orphans_at_entry);
        block
    }

    /// Skips a line that belongs to a construct whose header failed to parse:
    /// its `end <label>`, or an `else` / `case` line. Returns true if skipped.
    fn skip_orphan(&mut self, terminators: &[Kw]) -> bool {
        if self.orphan_ends.is_empty() {
            return false;
        }
        let owner = match self.peek_kw() {
            Some(Kw::End) => match self.peek_nth(1) {
                TokenKind::Kw(k) => k.as_str(),
                _ => return false,
            },
            Some(Kw::Else) if !terminators.contains(&Kw::Else) => "if",
            Some(Kw::Case) if !terminators.contains(&Kw::Case) => "match",
            _ => return false,
        };
        let Some(index) = self.orphan_ends.iter().rposition(|l| *l == owner) else {
            return false;
        };
        if self.at_kw(Kw::End) {
            self.orphan_ends.remove(index);
            self.bump();
            self.bump();
        } else {
            self.bump();
            self.recover_line();
        }
        true
    }

    /// Parses a condition followed by `then` / `do`. If the header is broken but
    /// the keyword is on the same line, parsing resumes after it so the body is
    /// still checked; otherwise the construct is registered as an orphan.
    fn parse_condition(&mut self, kw: Kw, label: &'static str) -> PResult<Expr> {
        let start = self.peek().span;
        let cond = self.parse_expr();
        if cond.is_ok() && self.expect_after_condition(kw).is_ok() {
            return cond;
        }
        if self.sync_past_on_line(kw) {
            return Ok(cond.unwrap_or_else(|_| error_expr(start)));
        }
        self.orphan_ends.push(label);
        Err(Reported)
    }

    fn at_stmt_end(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Newline | TokenKind::Eof)
            || matches!(self.peek_kw(), Some(Kw::End | Kw::Else | Kw::Case))
    }

    // ------------------------------------------------------------ statements

    pub(crate) fn parse_stmt(&mut self) -> PResult<Stmt> {
        let start = self.peek().span;
        let kind = match self.peek_kw() {
            Some(kw @ (Kw::Let | Kw::Var)) => {
                self.bump();
                let name = self.expect_lower("a variable name")?;
                let ty = if self.eat(&TokenKind::Colon) {
                    Some(self.parse_type()?)
                } else {
                    None
                };
                self.expect(&TokenKind::Eq)?;
                let value = self.parse_expr()?;
                StmtKind::Let {
                    mutable: kw == Kw::Var,
                    name,
                    ty,
                    value,
                }
            }
            Some(Kw::Return) => {
                self.bump();
                let value = if self.at_stmt_end() {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                StmtKind::Return(value)
            }
            Some(Kw::Break) => {
                self.bump();
                StmtKind::Break
            }
            Some(Kw::Continue) => {
                self.bump();
                StmtKind::Continue
            }
            Some(Kw::While) => {
                let while_span = self.bump().span;
                let cond = self.parse_expr();
                let invariants = match cond {
                    Ok(_) => self.parse_loop_clauses(true),
                    Err(Reported) => Err(Reported),
                };
                let (cond, (invariants, decreases)) = match (cond, invariants) {
                    (Ok(c), Ok(inv)) if self.expect_after_condition(Kw::Do).is_ok() => (c, inv),
                    (c, _) if self.sync_past_on_line(Kw::Do) => (
                        c.unwrap_or_else(|_| error_expr(while_span)),
                        (Vec::new(), None),
                    ),
                    _ => {
                        self.orphan_ends.push("while");
                        return Err(Reported);
                    }
                };
                let body = self.parse_block(&[Kw::End]);
                self.expect_end("while")?;
                StmtKind::While {
                    cond,
                    invariants,
                    decreases,
                    body,
                }
            }
            Some(Kw::For) => {
                let for_span = self.bump().span;
                let (var, iter, invariants) = match self.parse_for_header() {
                    Ok((var, iter, invariants)) => (Some(var), iter, invariants),
                    Err(Reported) if self.sync_past_on_line(Kw::Do) => {
                        (None, error_expr(for_span), Vec::new())
                    }
                    Err(Reported) => {
                        self.orphan_ends.push("for");
                        return Err(Reported);
                    }
                };
                let body = self.parse_block(&[Kw::End]);
                self.expect_end("for")?;
                StmtKind::For {
                    var,
                    iter,
                    invariants,
                    body,
                }
            }
            Some(Kw::Assert) => {
                self.bump();
                StmtKind::Assert(self.parse_expr()?)
            }
            Some(Kw::Note) => {
                self.bump();
                let (text, _) = self.expect_string("the note text (a string)")?;
                StmtKind::Note(text)
            }
            _ => {
                let expr = self.parse_expr()?;
                if self.at(&TokenKind::Eq) {
                    self.bump();
                    if !is_place(&expr) {
                        let d = Diagnostic::error(
                            codes::ASSIGN_TARGET,
                            expr.span,
                            "only variables and their fields can be assigned",
                        )
                        .with_help(
                            "declare a mutable variable with `var name = ...`, then assign to it",
                        );
                        self.report(d);
                    }
                    let value = self.parse_expr()?;
                    StmtKind::Assign {
                        target: expr,
                        value,
                    }
                } else {
                    StmtKind::Expr(expr)
                }
            }
        };
        Ok(Stmt {
            kind,
            span: self.span_from(start),
        })
    }

    /// `invariant` clauses between a loop's header and its `do`, each on its
    /// own line, and a `decreases` for a `while` (`measured`).
    fn parse_loop_clauses(&mut self, measured: bool) -> PResult<(Vec<Expr>, Option<Expr>)> {
        let mut invariants = Vec::new();
        let mut decreases = None;
        loop {
            match self.peek_past_newlines() {
                TokenKind::Kw(Kw::Invariant) => {
                    self.skip_newlines();
                    self.bump();
                    invariants.push(self.parse_expr()?);
                }
                TokenKind::Kw(Kw::Decreases) => {
                    self.skip_newlines();
                    let measure = self.parse_decreases()?;
                    if measured {
                        self.set_decreases(&mut decreases, measure);
                    } else {
                        let d = Diagnostic::error(
                            codes::MISPLACED,
                            measure.0,
                            "a `for` loop always ends: it needs no `decreases`",
                        )
                        .with_replacement(
                            measure.0,
                            "",
                            "remove the `decreases`",
                        );
                        self.report(d);
                    }
                }
                _ => break,
            }
        }
        let decreases = decreases.map(|(_, e): (Span, Expr)| e);
        // `do` may sit on the next line; the formatter decides the canonical layout.
        if matches!(self.peek_past_newlines(), TokenKind::Kw(Kw::Do)) {
            self.skip_newlines();
        }
        Ok((invariants, decreases))
    }

    fn parse_for_header(&mut self) -> PResult<(Ident, Expr, Vec<Expr>)> {
        let var = if self.at(&TokenKind::Underscore) {
            let tok = self.bump();
            Ident {
                name: "_".to_string(),
                span: tok.span,
            }
        } else {
            self.expect_lower("a loop variable")?
        };
        self.expect_kw(Kw::In)?;
        let iter = self.parse_expr()?;
        let (invariants, _) = self.parse_loop_clauses(false)?;
        self.expect_kw(Kw::Do)?;
        Ok((var, iter, invariants))
    }

    /// Expects `then` / `do` after a condition, with a targeted fix for `=`.
    fn expect_after_condition(&mut self, kw: Kw) -> PResult<()> {
        if self.at(&TokenKind::Eq) {
            let tok = self.peek().clone();
            let d = Diagnostic::error(
                codes::UNEXPECTED_TOKEN,
                tok.span,
                "`=` assigns; it cannot be used in a condition",
            )
            .with_expected(vec![format!("`{}`", kw.as_str())], tok.kind.describe())
            .with_help("compare with `==`")
            .with_replacement(tok.span, "==", "replace `=` with `==`");
            return Err(self.report(d));
        }
        self.expect_kw(kw)?;
        Ok(())
    }

    // ------------------------------------------------------------ expressions

    pub(crate) fn parse_expr(&mut self) -> PResult<Expr> {
        let lhs = self.parse_logic()?;
        if self.at(&TokenKind::FatArrow) {
            self.bump();
            let rhs = self.parse_expr()?;
            return Ok(binary(BinOp::Implies, lhs, rhs));
        }
        Ok(lhs)
    }

    fn parse_logic(&mut self) -> PResult<Expr> {
        let mut lhs = self.parse_not()?;
        let mut chain: Option<BinOp> = None;
        loop {
            let op = match self.peek_kw() {
                Some(Kw::And) => BinOp::And,
                Some(Kw::Or) => BinOp::Or,
                _ => break,
            };
            let tok = self.bump();
            if chain.is_some_and(|prev| prev != op) {
                let d = Diagnostic::error(
                    codes::MIXED_LOGIC,
                    tok.span,
                    "`and` and `or` cannot be mixed without parentheses",
                )
                .with_help("add parentheses to state the grouping, e.g. `(a and b) or c`");
                self.report(d);
            }
            chain = Some(op);
            let rhs = self.parse_not()?;
            lhs = binary(op, lhs, rhs);
        }
        Ok(lhs)
    }

    fn parse_not(&mut self) -> PResult<Expr> {
        if self.at_kw(Kw::Not) {
            let tok = self.bump();
            let operand = self.parse_not()?;
            return Ok(unary(UnaryOp::Not, tok.span, operand));
        }
        self.parse_compare()
    }

    fn parse_compare(&mut self) -> PResult<Expr> {
        let mut lhs = self.parse_range()?;
        let mut chained = false;
        while let Some(op) = cmp_op(self.peek_kind()) {
            let tok = self.bump();
            if chained {
                let d = Diagnostic::error(
                    codes::NON_ASSOCIATIVE,
                    tok.span,
                    "comparisons cannot be chained",
                )
                .with_help("write `a < b and b < c`");
                self.report(d);
            }
            chained = true;
            let rhs = self.parse_range()?;
            lhs = binary(op, lhs, rhs);
        }
        Ok(lhs)
    }

    fn parse_range(&mut self) -> PResult<Expr> {
        let mut lhs = self.parse_additive()?;
        let mut chained = false;
        while self.at(&TokenKind::DotDot) {
            let tok = self.bump();
            if chained {
                let d =
                    Diagnostic::error(codes::NON_ASSOCIATIVE, tok.span, "ranges cannot be chained");
                self.report(d);
            }
            chained = true;
            let rhs = self.parse_additive()?;
            lhs = binary(BinOp::Range, lhs, rhs);
        }
        Ok(lhs)
    }

    pub(crate) fn parse_additive(&mut self) -> PResult<Expr> {
        let mut lhs = self.parse_multiplicative()?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_multiplicative()?;
            lhs = binary(op, lhs, rhs);
        }
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> PResult<Expr> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Rem,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_unary()?;
            lhs = binary(op, lhs, rhs);
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> PResult<Expr> {
        if self.at(&TokenKind::Minus) {
            let tok = self.bump();
            let operand = self.parse_unary()?;
            return Ok(unary(UnaryOp::Neg, tok.span, operand));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> PResult<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            let start = expr.span;
            let kind = match self.peek_kind() {
                TokenKind::LParen => {
                    // A bare name may be a function value, whose parameters
                    // have no names: the resolver checks those labels.
                    let checked = !matches!(expr.kind, ExprKind::Name(_));
                    let args = self.parse_args_with(checked)?;
                    ExprKind::Call {
                        callee: Box::new(expr),
                        args,
                    }
                }
                TokenKind::Dot => {
                    self.bump();
                    let name = self.expect_ident("a field or method name")?;
                    ExprKind::Field {
                        base: Box::new(expr),
                        name,
                    }
                }
                TokenKind::Question => {
                    self.bump();
                    ExprKind::Try(Box::new(expr))
                }
                TokenKind::LBrace if is_ctor_path(&expr) => {
                    let fields = self.parse_field_inits()?;
                    ExprKind::Record {
                        ctor: Box::new(expr),
                        fields,
                    }
                }
                TokenKind::Kw(Kw::With) => {
                    self.bump();
                    if !self.at(&TokenKind::LBrace) {
                        return Err(self.unexpected(&["`{`".to_string()]));
                    }
                    let fields = self.parse_field_inits()?;
                    ExprKind::With {
                        base: Box::new(expr),
                        fields,
                    }
                }
                _ => break,
            };
            expr = Expr {
                kind,
                span: self.span_from(start),
            };
        }
        Ok(expr)
    }

    pub(crate) fn parse_args(&mut self) -> PResult<Vec<Arg>> {
        self.parse_args_with(true)
    }

    /// `(args)`; with `check`, a call of two or more arguments must label them all (E0102).
    fn parse_args_with(&mut self, check: bool) -> PResult<Vec<Arg>> {
        self.expect(&TokenKind::LParen)?;
        let args = self.with_newlines(false, |p| -> PResult<Vec<Arg>> {
            let mut args = Vec::new();
            loop {
                if p.at(&TokenKind::RParen) {
                    break;
                }
                let label = if matches!(p.peek_kind(), TokenKind::Ident(_))
                    && p.peek_nth(1) == &TokenKind::Colon
                {
                    let id = p.expect_ident("an argument label")?;
                    p.bump(); // `:`
                    Some(id)
                } else {
                    None
                };
                let value = p.parse_expr()?;
                args.push(Arg { label, value });
                if !p.eat(&TokenKind::Comma) {
                    break;
                }
            }
            p.expect(&TokenKind::RParen)?;
            Ok(args)
        })?;
        if check && let Some(d) = unlabelled_args(&args) {
            self.report(d);
        }
        Ok(args)
    }

    fn parse_field_inits(&mut self) -> PResult<Vec<FieldInit>> {
        self.expect(&TokenKind::LBrace)?;
        self.with_newlines(false, |p| -> PResult<Vec<FieldInit>> {
            let mut fields = Vec::new();
            loop {
                if p.at(&TokenKind::RBrace) {
                    break;
                }
                let name = p.expect_lower("a field name")?;
                let value = if p.eat(&TokenKind::Colon) {
                    p.parse_expr()?
                } else {
                    Expr {
                        kind: ExprKind::Name(name.name.clone()),
                        span: name.span,
                    }
                };
                fields.push(FieldInit { name, value });
                if !p.eat(&TokenKind::Comma) {
                    break;
                }
            }
            p.expect(&TokenKind::RBrace)?;
            Ok(fields)
        })
    }

    fn parse_primary(&mut self) -> PResult<Expr> {
        let tok = self.peek().clone();
        let kind = match &tok.kind {
            TokenKind::Int(t) => ExprKind::Lit(Lit::Int(t.clone())),
            TokenKind::Float(t) => ExprKind::Lit(Lit::Float(t.clone())),
            TokenKind::Str(s) => ExprKind::Lit(Lit::Str(s.clone())),
            TokenKind::Kw(Kw::True) => ExprKind::Lit(Lit::Bool(true)),
            TokenKind::Kw(Kw::False) => ExprKind::Lit(Lit::Bool(false)),
            TokenKind::Ident(name) => ExprKind::Name(name.clone()),
            TokenKind::Kw(Kw::SelfKw) => ExprKind::SelfRef,
            TokenKind::Question => ExprKind::Hole(None),
            TokenKind::HoleNamed(name) => ExprKind::Hole(Some(name.clone())),
            TokenKind::FStr(parts) => {
                let parts = parts.clone();
                self.bump();
                let parts = parts
                    .into_iter()
                    .map(|part| match part {
                        FPart::Text(t) => StrPart::Text(t),
                        FPart::Expr { span, .. } => StrPart::Expr(self.parse_interpolation(span)),
                    })
                    .collect();
                return Ok(Expr {
                    kind: ExprKind::Interpolated(parts),
                    span: tok.span,
                });
            }
            TokenKind::LParen => {
                self.bump();
                return self.with_newlines(false, |p| -> PResult<Expr> {
                    let inner = p.parse_expr()?;
                    p.expect(&TokenKind::RParen)?;
                    Ok(inner)
                });
            }
            TokenKind::LBracket => {
                self.bump();
                let items = self.with_newlines(false, |p| -> PResult<Vec<Expr>> {
                    let mut items = Vec::new();
                    loop {
                        if p.at(&TokenKind::RBracket) {
                            break;
                        }
                        items.push(p.parse_expr()?);
                        if !p.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    p.expect(&TokenKind::RBracket)?;
                    Ok(items)
                })?;
                return Ok(Expr {
                    kind: ExprKind::List(items),
                    span: self.span_from(tok.span),
                });
            }
            TokenKind::Kw(Kw::If) => return self.parse_if(),
            TokenKind::Kw(Kw::Match) => return self.parse_match(),
            TokenKind::Kw(Kw::Fn) => return self.parse_lambda(),
            _ => return Err(self.unexpected(&["an expression".to_string()])),
        };
        self.bump();
        Ok(Expr {
            kind,
            span: tok.span,
        })
    }

    /// Parses the source of one `{...}` of an f-string as an expression, with
    /// spans pointing into the file.
    fn parse_interpolation(&mut self, span: Span) -> Expr {
        let shift = |s: Span| Span::new(s.lo + span.lo, s.hi + span.lo);
        let lexed = lex(&self.src[span.lo..span.hi]);
        let mut toks = lexed.tokens;
        for t in &mut toks {
            t.span = shift(t.span);
        }
        for mut d in lexed.diagnostics {
            d.span = shift(d.span);
            if let Some(fix) = &mut d.fix {
                fix.edits.iter_mut().for_each(|e| e.span = shift(e.span));
            }
            self.report(d);
        }
        let mut sub = Parser::sub(self.src, toks, span.lo);
        let expr = sub.parse_expr();
        if expr.is_ok() && !sub.at(&TokenKind::Eof) {
            sub.unexpected(&["`}`".to_string()]);
        }
        for d in std::mem::take(&mut sub.diags) {
            self.report(d);
        }
        expr.unwrap_or_else(|_| error_expr(span))
    }

    fn parse_if(&mut self) -> PResult<Expr> {
        let start = self.bump().span; // `if`
        let mut branches = Vec::new();
        let mut else_block = None;
        loop {
            let cond = self.parse_condition(Kw::Then, "if")?;
            let body = self.parse_block(&[Kw::Else, Kw::End]);
            branches.push(IfBranch { cond, body });
            if self.at_kw(Kw::Else) {
                self.bump();
                if self.eat_kw(Kw::If) {
                    continue;
                }
                else_block = Some(self.parse_block(&[Kw::End]));
            }
            break;
        }
        self.expect_end("if")?;
        Ok(Expr {
            kind: ExprKind::If {
                branches,
                else_block,
            },
            span: self.span_from(start),
        })
    }

    fn parse_match(&mut self) -> PResult<Expr> {
        let start = self.bump().span; // `match`
        let scrutinee = match self.parse_expr() {
            Ok(e) => e,
            Err(Reported) => {
                self.recover_line();
                error_expr(start)
            }
        };
        let mut arms = Vec::new();
        self.skip_newlines();
        while self.at_kw(Kw::Case) {
            let case_span = self.bump().span;
            let (pattern, guard) = match self.parse_arm_header() {
                Ok(header) => header,
                Err(Reported) => {
                    if !self.sync_past_on_line(Kw::Then) {
                        self.recover_line();
                    }
                    let error = Pattern {
                        kind: PatternKind::Error,
                        span: case_span,
                    };
                    (error, None)
                }
            };
            let body = self.parse_block(&[Kw::Case, Kw::End]);
            arms.push(MatchArm {
                pattern,
                guard,
                body,
                span: self.span_from(case_span),
            });
        }
        if arms.is_empty() {
            return Err(self.unexpected(&["`case`".to_string()]));
        }
        self.expect_end("match")?;
        Ok(Expr {
            kind: ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            span: self.span_from(start),
        })
    }

    fn parse_arm_header(&mut self) -> PResult<(Pattern, Option<Expr>)> {
        let pattern = self.parse_pattern()?;
        let guard = if self.eat_kw(Kw::If) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        self.expect_kw(Kw::Then)?;
        Ok((pattern, guard))
    }

    fn parse_lambda(&mut self) -> PResult<Expr> {
        let start = self.bump().span; // `fn`
        if let TokenKind::Ident(name) = self.peek_kind().clone() {
            let tok = self.peek().clone();
            let d = Diagnostic::error(codes::MISPLACED, tok.span, "named functions cannot be nested")
                .with_help(format!(
                    "declare `{name}` at the top level, or bind a lambda: `let {name} = fn(...) do ... end fn`"
                ));
            self.report(d);
            self.bump(); // parse the rest as a lambda so the body is still checked
        }
        let header = self.parse_lambda_header();
        let (params, ret) = match header {
            Ok(h) => h,
            Err(Reported) if self.sync_past_on_line(Kw::Do) => (Vec::new(), None),
            Err(Reported) => {
                self.orphan_ends.push("fn");
                return Err(Reported);
            }
        };
        let body = self.parse_block(&[Kw::End]);
        self.expect_end("fn")?;
        Ok(Expr {
            kind: ExprKind::Lambda { params, ret, body },
            span: self.span_from(start),
        })
    }

    fn parse_lambda_header(&mut self) -> PResult<(Vec<LambdaParam>, Option<Type>)> {
        self.expect(&TokenKind::LParen)?;
        let params = self.with_newlines(false, |p| -> PResult<Vec<LambdaParam>> {
            let mut params = Vec::new();
            loop {
                if p.at(&TokenKind::RParen) {
                    break;
                }
                let name = p.expect_lower("a parameter name")?;
                let ty = if p.eat(&TokenKind::Colon) {
                    Some(p.parse_type()?)
                } else {
                    None
                };
                params.push(LambdaParam { name, ty });
                if !p.eat(&TokenKind::Comma) {
                    break;
                }
            }
            p.expect(&TokenKind::RParen)?;
            Ok(params)
        })?;
        let ret = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect_kw(Kw::Do)?;
        Ok((params, ret))
    }
}

/// Stand-in for an expression that failed to parse (already reported).
fn error_expr(span: Span) -> Expr {
    Expr {
        kind: ExprKind::Error,
        span,
    }
}

pub(crate) fn cmp_op(kind: &TokenKind) -> Option<BinOp> {
    Some(match kind {
        TokenKind::EqEq => BinOp::Eq,
        TokenKind::NotEq => BinOp::Ne,
        TokenKind::Lt => BinOp::Lt,
        TokenKind::Le => BinOp::Le,
        TokenKind::Gt => BinOp::Gt,
        TokenKind::Ge => BinOp::Ge,
        _ => return None,
    })
}

fn binary(op: BinOp, lhs: Expr, rhs: Expr) -> Expr {
    Expr {
        span: lhs.span.to(rhs.span),
        kind: ExprKind::Binary {
            op,
            lhs: Box::new(lhs),
            rhs: Box::new(rhs),
        },
    }
}

pub(crate) fn unary(op: UnaryOp, op_span: Span, operand: Expr) -> Expr {
    Expr {
        span: op_span.to(operand.span),
        kind: ExprKind::Unary {
            op,
            operand: Box::new(operand),
        },
    }
}

/// `Account`, `WithdrawError.Frozen`, `bank.Account`: may be followed by a record literal.
fn is_ctor_path(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Name(name) => starts_upper(name),
        ExprKind::Field { base, name } => starts_upper(&name.name) && is_path(base),
        _ => false,
    }
}

fn is_path(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Name(_) => true,
        ExprKind::Field { base, .. } => is_path(base),
        _ => false,
    }
}

/// Assignable places: `x`, `x.field`, `self.field`.
fn is_place(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Name(name) => !starts_upper(name),
        ExprKind::SelfRef => true,
        ExprKind::Field { base, name } => !starts_upper(&name.name) && is_place(base),
        _ => false,
    }
}

/// E0102 when a call of two or more arguments leaves some unlabelled.
pub(crate) fn unlabelled_args(args: &[Arg]) -> Option<Diagnostic> {
    if args.len() < 2 {
        return None;
    }
    let unlabelled: Vec<&Arg> = args.iter().filter(|a| a.label.is_none()).collect();
    let first = unlabelled.first()?;
    let d = Diagnostic::error(
        codes::POSITIONAL_ARG,
        first.value.span,
        format!(
            "calls with {} arguments must label every argument ({} unlabelled)",
            args.len(),
            unlabelled.len()
        ),
    )
    .with_help("write `name: value` for each argument, e.g. `transfer(from: a, to: b)`");
    Some(d)
}
