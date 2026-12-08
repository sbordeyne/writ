//! Patterns for `match` arms.

use super::{PResult, Parser};
use crate::ast::*;
use crate::naming::starts_upper;
use crate::token::{Kw, TokenKind};

impl<'a> Parser<'a> {
    pub(crate) fn parse_pattern(&mut self) -> PResult<Pattern> {
        let start = self.peek().span;
        let kind = match self.peek_kind().clone() {
            TokenKind::Underscore => {
                self.bump();
                PatternKind::Wildcard
            }
            TokenKind::Int(_) | TokenKind::Float(_) | TokenKind::Str(_) => PatternKind::Lit {
                negative: false,
                lit: self.parse_pattern_lit()?,
            },
            TokenKind::Kw(Kw::True) | TokenKind::Kw(Kw::False) => PatternKind::Lit {
                negative: false,
                lit: self.parse_pattern_lit()?,
            },
            TokenKind::Minus => {
                self.bump();
                if !matches!(self.peek_kind(), TokenKind::Int(_) | TokenKind::Float(_)) {
                    return Err(self.unexpected(&["a number".to_string()]));
                }
                PatternKind::Lit {
                    negative: true,
                    lit: self.parse_pattern_lit()?,
                }
            }
            TokenKind::Ident(name)
                if !starts_upper(&name) && self.peek_nth(1) != &TokenKind::Dot =>
            {
                let id = self.expect_lower("a binding name")?;
                PatternKind::Binding(id.name)
            }
            TokenKind::Ident(_) => {
                let path = self.parse_ctor_path()?;
                let payload = if self.at(&TokenKind::LParen) {
                    self.bump();
                    let inner = self.with_newlines(false, |p| -> PResult<Pattern> {
                        let inner = p.parse_pattern()?;
                        p.expect(&TokenKind::RParen)?;
                        Ok(inner)
                    })?;
                    CtorPayload::Positional(Box::new(inner))
                } else if self.at(&TokenKind::LBrace) {
                    self.bump();
                    self.with_newlines(false, |p| p.parse_field_patterns())?
                } else {
                    CtorPayload::None
                };
                PatternKind::Ctor { path, payload }
            }
            _ => return Err(self.unexpected(&["a pattern".to_string()])),
        };
        Ok(Pattern {
            kind,
            span: self.span_from(start),
        })
    }

    /// `Account`, `WithdrawError.Frozen`, `bank.Account`: lower-case module
    /// segments first, then upper-case type and variant segments.
    fn parse_ctor_path(&mut self) -> PResult<Vec<Ident>> {
        let mut path = Vec::new();
        while let TokenKind::Ident(name) = self.peek_kind()
            && !starts_upper(name)
            && self.peek_nth(1) == &TokenKind::Dot
        {
            path.push(self.expect_lower("a module name")?);
            self.bump(); // `.`
        }
        path.push(self.expect_upper("a constructor")?);
        while self.eat(&TokenKind::Dot) {
            path.push(self.expect_upper("a constructor")?);
        }
        Ok(path)
    }

    fn parse_pattern_lit(&mut self) -> PResult<Lit> {
        let tok = self.bump();
        Ok(match tok.kind {
            TokenKind::Int(t) => Lit::Int(t),
            TokenKind::Float(t) => Lit::Float(t),
            TokenKind::Str(s) => Lit::Str(s),
            TokenKind::Kw(Kw::True) => Lit::Bool(true),
            TokenKind::Kw(Kw::False) => Lit::Bool(false),
            _ => unreachable!("caller checked the token kind"),
        })
    }

    fn parse_field_patterns(&mut self) -> PResult<CtorPayload> {
        let mut fields = Vec::new();
        let mut rest = false;
        loop {
            if self.at(&TokenKind::RBrace) {
                break;
            }
            if self.eat(&TokenKind::DotDot) {
                rest = true;
                break;
            }
            let name = self.expect_lower("a field name")?;
            let pattern = if self.eat(&TokenKind::Colon) {
                self.parse_pattern()?
            } else {
                Pattern {
                    kind: PatternKind::Binding(name.name.clone()),
                    span: name.span,
                }
            };
            fields.push(FieldPattern { name, pattern });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RBrace)?;
        Ok(CtorPayload::Fields { fields, rest })
    }
}
