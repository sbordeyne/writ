//! Types and refinements.

use super::expr::{cmp_op, unary};
use super::{PResult, Parser};
use crate::ast::*;
use crate::diagnostic::{Diagnostic, codes};
use crate::naming;
use crate::token::{Kw, TokenKind};

impl<'a> Parser<'a> {
    pub(crate) fn parse_type(&mut self) -> PResult<Type> {
        let base = self.parse_base_type()?;
        if self.at_kw(Kw::Where) {
            self.bump();
            let refinement = self.parse_refinement()?;
            let span = base.span.to(refinement.span);
            return Ok(Type {
                kind: TypeKind::Refined {
                    base: Box::new(base),
                    refinement: Box::new(refinement),
                },
                span,
            });
        }
        Ok(base)
    }

    fn parse_base_type(&mut self) -> PResult<Type> {
        let start = self.peek().span;
        if self.at_kw(Kw::Fn) {
            self.bump();
            self.expect(&TokenKind::LParen)?;
            let params = self.with_newlines(false, |p| -> PResult<Vec<Type>> {
                let mut params = Vec::new();
                loop {
                    if p.at(&TokenKind::RParen) {
                        break;
                    }
                    params.push(p.parse_type()?);
                    if !p.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                p.expect(&TokenKind::RParen)?;
                Ok(params)
            })?;
            self.expect(&TokenKind::Arrow)?;
            let ret = self.parse_type()?;
            return Ok(Type {
                kind: TypeKind::Fn {
                    params,
                    ret: Box::new(ret),
                },
                span: self.span_from(start),
            });
        }

        let mut path = vec![self.expect_ident("a type")?];
        while self.at(&TokenKind::Dot) {
            self.bump();
            path.push(self.expect_ident("a type name")?);
        }
        let last = path.last().expect("path is never empty").clone();
        if !naming::starts_upper(&last.name) {
            let fixed = naming::to_upper_camel(&last.name);
            let mut d = Diagnostic::error(
                codes::NAMING,
                last.span,
                format!(
                    "`{}` is not a type name; types are UpperCamelCase",
                    last.name
                ),
            );
            if naming::is_upper_camel(&fixed) {
                d = d.with_replacement(
                    last.span,
                    fixed.clone(),
                    format!("did you mean `{fixed}`?"),
                );
            }
            self.report(d);
        }
        let args = if self.at(&TokenKind::Lt) {
            self.bump();
            self.with_newlines(false, |p| -> PResult<Vec<Type>> {
                let mut args = Vec::new();
                loop {
                    if p.at(&TokenKind::Gt) {
                        break;
                    }
                    args.push(p.parse_type()?);
                    if !p.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                p.expect(&TokenKind::Gt)?;
                Ok(args)
            })?
        } else {
            Vec::new()
        };
        Ok(Type {
            kind: TypeKind::Named { path, args },
            span: self.span_from(start),
        })
    }

    fn parse_refinement(&mut self) -> PResult<Refinement> {
        let first = self.parse_refine_unary()?;
        let mut items = vec![first];
        let mut op: Option<BinOp> = None;
        loop {
            let this = match self.peek_kw() {
                Some(Kw::And) => BinOp::And,
                Some(Kw::Or) => BinOp::Or,
                _ => break,
            };
            let tok = self.bump();
            if op.is_some_and(|prev| prev != this) {
                let d = Diagnostic::error(
                    codes::MIXED_LOGIC,
                    tok.span,
                    "`and` and `or` cannot be mixed without parentheses",
                )
                .with_help("group with parentheses, e.g. `(> 0 and < 10) or == 100`");
                self.report(d);
            }
            op = Some(this);
            items.push(self.parse_refine_unary()?);
        }
        if items.len() == 1 {
            return Ok(items.pop().expect("one item"));
        }
        let span = items[0].span.to(items[items.len() - 1].span);
        let kind = if op == Some(BinOp::And) {
            RefinementKind::All(items)
        } else {
            RefinementKind::Any(items)
        };
        Ok(Refinement { kind, span })
    }

    fn parse_refine_unary(&mut self) -> PResult<Refinement> {
        if self.at_kw(Kw::Not) {
            let start = self.bump().span;
            let inner = self.parse_refine_unary()?;
            return Ok(Refinement {
                span: start.to(inner.span),
                kind: RefinementKind::Not(Box::new(inner)),
            });
        }
        self.parse_refine_atom()
    }

    fn parse_refine_atom(&mut self) -> PResult<Refinement> {
        let start = self.peek().span;
        if let Some(op) = cmp_op(self.peek_kind()) {
            self.bump();
            let value = self.parse_additive()?;
            return Ok(Refinement {
                kind: RefinementKind::Compare { op, value },
                span: self.span_from(start),
            });
        }
        let is_range = match self.peek_kind() {
            TokenKind::Minus | TokenKind::Int(_) | TokenKind::Float(_) => true,
            TokenKind::Ident(_) => self.peek_nth(1) == &TokenKind::DotDot,
            _ => false,
        };
        if is_range {
            let lo = self.parse_range_bound()?;
            self.expect(&TokenKind::DotDot)?;
            let hi = self.parse_range_bound()?;
            return Ok(Refinement {
                kind: RefinementKind::Range { lo, hi },
                span: self.span_from(start),
            });
        }
        match self.peek_kind() {
            TokenKind::LParen => {
                self.bump();
                self.with_newlines(false, |p| -> PResult<Refinement> {
                    let inner = p.parse_refinement()?;
                    p.expect(&TokenKind::RParen)?;
                    Ok(inner)
                })
            }
            TokenKind::Ident(_) => {
                let name = self.expect_lower("a predicate name")?;
                let args = if self.at(&TokenKind::LParen) {
                    self.parse_args()?
                } else {
                    Vec::new()
                };
                Ok(Refinement {
                    kind: RefinementKind::Predicate { name, args },
                    span: self.span_from(start),
                })
            }
            _ => Err(self.unexpected(&[
                "a refinement (`> 0`, `0..100`, a predicate name, `not`, or `(`)".to_string(),
            ])),
        }
    }

    fn parse_range_bound(&mut self) -> PResult<Expr> {
        let start = self.peek().span;
        let negative = self.at(&TokenKind::Minus);
        if negative {
            self.bump();
        }
        let tok = self.peek().clone();
        let kind = match tok.kind {
            TokenKind::Int(t) => ExprKind::Lit(Lit::Int(t)),
            TokenKind::Float(t) => ExprKind::Lit(Lit::Float(t)),
            TokenKind::Ident(name) if !negative => ExprKind::Name(name),
            _ => return Err(self.unexpected(&["a number or a constant name".to_string()])),
        };
        self.bump();
        let value = Expr {
            kind,
            span: tok.span,
        };
        Ok(if negative {
            unary(UnaryOp::Neg, start, value)
        } else {
            value
        })
    }
}
