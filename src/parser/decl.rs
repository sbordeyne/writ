//! Declarations: `use`, functions, records, enums, aliases, constants,
//! interfaces, implementations and tests.

use super::{PResult, Parser};
use crate::ast::*;
use crate::diagnostic::{Diagnostic, codes};
use crate::span::Span;
use crate::token::{Kw, TokenKind};

/// Where a function signature appears; decides whether `self` is allowed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FnContext {
    Free,
    Interface,
    Impl,
}

impl<'a> Parser<'a> {
    pub(crate) fn parse_use(&mut self) -> PResult<Use> {
        let start = self.bump().span; // `use`
        let mut path = vec![self.expect_ident("a module path")?];
        while self.eat(&TokenKind::Dot) {
            path.push(self.expect_ident("a path segment")?);
        }
        let alias = if self.eat_kw(Kw::As) {
            Some(self.expect_ident("an alias")?)
        } else {
            None
        };
        Ok(Use {
            path,
            alias,
            span: self.span_from(start),
        })
    }

    pub(crate) fn parse_decl(&mut self) -> PResult<Decl> {
        let start = self.peek().span;
        let pub_tok = if self.at_kw(Kw::Pub) {
            Some(self.bump())
        } else {
            None
        };
        let public = pub_tok.is_some();
        let kind = match self.peek_kw() {
            Some(Kw::Fn) => DeclKind::Fn(self.parse_fn_decl(FnContext::Free)?),
            Some(Kw::Extern) => self.parse_extern()?,
            Some(Kw::Record) => DeclKind::Record(self.parse_record()?),
            Some(Kw::Enum) => DeclKind::Enum(self.parse_enum()?),
            Some(Kw::Type) => DeclKind::TypeAlias(self.parse_type_alias()?),
            Some(Kw::Const) => DeclKind::Const(self.parse_const()?),
            Some(Kw::Interface) => DeclKind::Interface(self.parse_interface()?),
            Some(kw @ (Kw::Impl | Kw::Test)) => {
                if let Some(tok) = &pub_tok {
                    let remove = Span::new(tok.span.lo, self.peek().span.lo);
                    let d = Diagnostic::error(
                        codes::MISPLACED,
                        tok.span,
                        format!("`{}` blocks cannot be `pub`", kw.as_str()),
                    )
                    .with_help("mark individual methods `pub` instead")
                    .with_replacement(remove, "", "remove `pub`");
                    self.report(d);
                }
                if kw == Kw::Impl {
                    DeclKind::Impl(self.parse_impl()?)
                } else {
                    DeclKind::Test(self.parse_test()?)
                }
            }
            _ => {
                return Err(self.unexpected(&[
                    "a declaration (`fn`, `extern`, `record`, `enum`, `type`, `const`, `interface`, `impl`, `test`)".to_string(),
                    "`use`".to_string(),
                ]))
            }
        };
        if public {
            self.require_intent(kind.keyword(), kind.name(), kind.intent());
        }
        Ok(Decl {
            public,
            kind,
            span: self.span_from(start),
        })
    }

    /// Public items must say why they exist.
    fn require_intent(&mut self, keyword: &str, name: Option<&Ident>, intent: Option<&Intent>) {
        if intent.is_some() {
            return;
        }
        if let Some(name) = name {
            let d = Diagnostic::error(
                codes::MISSING_INTENT,
                name.span,
                format!("public {keyword} `{}` has no `intent`", name.name),
            )
            .with_help("public items state why they exist: add `intent \"<one sentence>\"` to the declaration");
            self.report(d);
        }
    }

    // ------------------------------------------------------------ functions

    fn parse_intent_clause(&mut self) -> PResult<Intent> {
        let start = self.expect_kw(Kw::Intent)?.span;
        let (text, _) = self.expect_string("the intent text (a string)")?;
        let span = self.span_from(start);
        if text.trim().is_empty() {
            let d = Diagnostic::error(codes::MISSING_INTENT, span, "`intent` must not be empty")
                .with_help("one sentence saying what this is for and why it exists");
            self.report(d);
        }
        Ok(Intent { text, span })
    }

    /// `decreases e`, the keyword already next: the clause's span and `e`.
    pub(crate) fn parse_decreases(&mut self) -> PResult<(Span, Expr)> {
        let start = self.bump().span;
        let e = self.parse_expr()?;
        Ok((start.to(e.span), e))
    }

    /// Keeps the first `decreases`; a second one is reported with a fix removing it.
    pub(crate) fn set_decreases(&mut self, slot: &mut Option<(Span, Expr)>, measure: (Span, Expr)) {
        if slot.is_some() {
            let d = Diagnostic::error(
                codes::DUPLICATE_DECREASES,
                measure.0,
                "duplicate `decreases`",
            )
            .with_help("a function or loop has at most one termination measure")
            .with_replacement(measure.0, "", "remove this `decreases`");
            self.report(d);
        } else {
            *slot = Some(measure);
        }
    }

    /// `@name(label: literal, ...)`, the `@` next.
    fn parse_attribute(&mut self) -> PResult<Attribute> {
        let start = self.bump().span;
        let name = self.expect_lower("an attribute name")?;
        self.expect(&TokenKind::LParen)?;
        let args = self.with_newlines(false, |p| -> PResult<Vec<AttributeArg>> {
            let mut args = Vec::new();
            while !p.at(&TokenKind::RParen) {
                let label = p.expect_lower("an argument name")?;
                p.expect(&TokenKind::Colon)?;
                let value = match p.peek_kind().clone() {
                    TokenKind::Str(s) => Lit::Str(s),
                    TokenKind::Int(n) => Lit::Int(n),
                    TokenKind::Float(x) => Lit::Float(x),
                    TokenKind::Kw(Kw::True) => Lit::Bool(true),
                    TokenKind::Kw(Kw::False) => Lit::Bool(false),
                    _ => return Err(p.unexpected(&["a literal".to_string()])),
                };
                let end = p.bump().span;
                args.push(AttributeArg {
                    span: label.span.to(end),
                    label,
                    value,
                });
                if !p.eat(&TokenKind::Comma) {
                    break;
                }
            }
            Ok(args)
        })?;
        let end = self.expect(&TokenKind::RParen)?.span;
        Ok(Attribute {
            name,
            args,
            span: start.to(end),
        })
    }

    fn set_intent(&mut self, slot: &mut Option<Intent>, intent: Intent) {
        if slot.is_some() {
            let d = Diagnostic::error(codes::DUPLICATE_INTENT, intent.span, "duplicate `intent`")
                .with_help("a declaration has at most one intent")
                .with_replacement(intent.span, "", "remove this `intent`");
            self.report(d);
        } else {
            *slot = Some(intent);
        }
    }

    /// `intent "..."` that may follow a one-line declaration, possibly on the next line.
    fn parse_trailing_intent(&mut self) -> PResult<Option<Intent>> {
        if matches!(self.peek_past_newlines(), TokenKind::Kw(Kw::Intent)) {
            self.skip_newlines();
            Ok(Some(self.parse_intent_clause()?))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn parse_fn_sig(&mut self, ctx: FnContext) -> PResult<FnSig> {
        let start = self.expect_kw(Kw::Fn)?.span;
        if self.at(&TokenKind::LParen) {
            let tok = self.peek().clone();
            let d = Diagnostic::error(
                codes::UNEXPECTED_TOKEN,
                tok.span,
                "expected a function name",
            )
            .with_help("anonymous functions are expressions and can only appear inside a body");
            return Err(self.report(d));
        }
        let name = self.expect_lower("a function name")?;
        let generics = self.parse_generic_params()?;
        let params = self.parse_params(ctx)?;
        let mut ret = None;
        let mut requires = Vec::new();
        let mut ensures = Vec::new();
        let mut decreases = None;
        let mut intent = None;
        loop {
            match self.peek_past_newlines().clone() {
                TokenKind::Arrow
                    if ret.is_none()
                        && requires.is_empty()
                        && ensures.is_empty()
                        && intent.is_none() =>
                {
                    self.skip_newlines();
                    self.bump();
                    ret = Some(self.parse_type()?);
                }
                TokenKind::Kw(Kw::Requires) => {
                    self.skip_newlines();
                    self.bump();
                    requires.push(self.parse_expr()?);
                }
                TokenKind::Kw(Kw::Ensures) => {
                    self.skip_newlines();
                    self.bump();
                    ensures.push(self.parse_expr()?);
                }
                TokenKind::Kw(Kw::Decreases) => {
                    self.skip_newlines();
                    let measure = self.parse_decreases()?;
                    self.set_decreases(&mut decreases, measure);
                }
                TokenKind::Kw(Kw::Intent) => {
                    self.skip_newlines();
                    let i = self.parse_intent_clause()?;
                    self.set_intent(&mut intent, i);
                }
                _ => break,
            }
        }
        Ok(FnSig {
            name,
            generics,
            params,
            ret,
            requires,
            ensures,
            decreases: decreases.map(|(_, e)| e),
            intent,
            span: self.span_from(start),
        })
    }

    pub(crate) fn parse_fn_decl(&mut self, ctx: FnContext) -> PResult<FnDecl> {
        let sig = self.parse_fn_sig(ctx)?;
        self.skip_newlines();
        if !self.at_kw(Kw::Do) {
            let mut expected = vec!["`do`".to_string()];
            if sig.ret.is_none() && sig.requires.is_empty() && sig.ensures.is_empty() {
                expected.push("`->`".to_string());
            }
            expected
                .extend(["`requires`", "`ensures`", "`decreases`", "`intent`"].map(String::from));
            return Err(self.unexpected(&expected));
        }
        self.bump();
        let body = self.parse_block(&[Kw::End]);
        self.expect_decl_end(&sig.name)?;
        Ok(FnDecl { sig, body })
    }

    /// `extern fn sig` or `extern type Name<T>`: declarations with no body,
    /// provided by the compiler or runtime (the standard library, FFI).
    fn parse_extern(&mut self) -> PResult<DeclKind> {
        self.bump(); // `extern`
        match self.peek_kw() {
            Some(Kw::Fn) => {
                let sig = self.parse_fn_sig(FnContext::Free)?;
                if matches!(self.peek_past_newlines(), TokenKind::Kw(Kw::Do)) {
                    self.skip_newlines();
                    let tok = self.bump();
                    let d =
                        Diagnostic::error(codes::MISPLACED, tok.span, "an `extern fn` has no body")
                            .with_help("remove `extern` to define the function here");
                    self.report(d);
                    self.parse_block(&[Kw::End]);
                    self.expect_end(&sig.name.name)?;
                }
                Ok(DeclKind::ExternFn(sig))
            }
            Some(Kw::Type) => {
                self.bump();
                let (owner, name) = self.parse_type_decl_name()?;
                let generics = self.parse_generic_params()?;
                if self.at(&TokenKind::Eq) {
                    let tok = self.peek().clone();
                    let d = Diagnostic::error(
                        codes::MISPLACED,
                        tok.span,
                        "an `extern type` has no definition",
                    )
                    .with_help("remove `extern` to declare a type alias: `type Name = Type`");
                    return Err(self.report(d));
                }
                let intent = self.parse_trailing_intent()?;
                Ok(DeclKind::ExternType(ExternType {
                    owner,
                    name,
                    generics,
                    intent,
                }))
            }
            _ => Err(self.unexpected(&["`fn`".to_string(), "`type`".to_string()])),
        }
    }

    pub(crate) fn parse_generic_params(&mut self) -> PResult<Vec<GenericParam>> {
        if !self.at(&TokenKind::Lt) {
            return Ok(Vec::new());
        }
        self.bump();
        self.with_newlines(false, |p| -> PResult<Vec<GenericParam>> {
            let mut generics = Vec::new();
            loop {
                if p.at(&TokenKind::Gt) {
                    break;
                }
                let name = p.expect_upper("a type parameter")?;
                let mut bounds = Vec::new();
                if p.eat(&TokenKind::Colon) {
                    bounds.push(p.parse_type()?);
                    while p.eat(&TokenKind::Plus) {
                        bounds.push(p.parse_type()?);
                    }
                }
                generics.push(GenericParam { name, bounds });
                if !p.eat(&TokenKind::Comma) {
                    break;
                }
            }
            p.expect_generic_close()?;
            Ok(generics)
        })
    }

    fn parse_params(&mut self, ctx: FnContext) -> PResult<Vec<Param>> {
        self.expect(&TokenKind::LParen)?;
        self.with_newlines(false, |p| -> PResult<Vec<Param>> {
            let mut params = Vec::new();
            loop {
                if p.at(&TokenKind::RParen) {
                    break;
                }
                let mutable = p.eat_kw(Kw::Var);
                if p.at_kw(Kw::SelfKw) {
                    let tok = p.bump();
                    if ctx == FnContext::Free {
                        let d = Diagnostic::error(
                            codes::SELF_PARAM,
                            tok.span,
                            "`self` is only allowed in `impl` and `interface` methods",
                        )
                        .with_help("pass the value as a named parameter instead");
                        p.report(d);
                    } else if !params.is_empty() {
                        let d = Diagnostic::error(
                            codes::SELF_PARAM,
                            tok.span,
                            "`self` must be the first parameter",
                        );
                        p.report(d);
                    }
                    let span = p.span_from(tok.span);
                    params.push(if mutable {
                        Param::VarSelf(span)
                    } else {
                        Param::SelfParam(span)
                    });
                } else {
                    let name = p.expect_lower("a parameter name")?;
                    let ty = p.expect_field_type(&name, "parameter")?;
                    params.push(Param::Named { name, ty, mutable });
                }
                if !p.eat(&TokenKind::Comma) {
                    break;
                }
            }
            p.expect(&TokenKind::RParen)?;
            Ok(params)
        })
    }

    // ------------------------------------------------------------ data types

    /// Each item of a record / enum / interface body must end its line.
    fn expect_item_end(&mut self) -> PResult<()> {
        if matches!(self.peek_kind(), TokenKind::Newline | TokenKind::Eof) || self.at_kw(Kw::End) {
            Ok(())
        } else {
            Err(self.unexpected(&["newline".to_string()]))
        }
    }

    /// `: Type` after a parameter, field or constant name. When the type is
    /// simply missing (`amount)`), the error is reported and parsing continues
    /// with an error type so the rest of the file is still checked.
    fn expect_field_type(&mut self, name: &Ident, what: &str) -> PResult<Type> {
        if self.at(&TokenKind::Colon) {
            self.bump();
            return self.parse_type();
        }
        let tok = self.peek().clone();
        let d = Diagnostic::error(
            codes::MISSING_TYPE,
            name.span,
            format!("{what} `{}` needs a type", name.name),
        )
        .with_expected(vec!["`:`".to_string()], tok.kind.describe())
        .with_help("types are mandatory at boundaries: write `name: Type`");
        let reported = self.report(d);
        let recoverable = matches!(
            tok.kind,
            TokenKind::Comma
                | TokenKind::RParen
                | TokenKind::RBrace
                | TokenKind::Newline
                | TokenKind::Eq
        );
        if !recoverable {
            return Err(reported);
        }
        Ok(Type {
            kind: TypeKind::Error,
            span: Span::at(name.span.hi),
        })
    }

    fn parse_record(&mut self) -> PResult<RecordDecl> {
        self.bump(); // `record`
        let (owner, name) = self.parse_type_decl_name()?;
        let generics = self.parse_generic_params()?;
        let mut intent = None;
        let mut fields = Vec::new();
        let mut invariants = Vec::new();
        loop {
            self.skip_newlines();
            match self.peek_kw() {
                Some(Kw::End) => break,
                Some(Kw::Intent) => {
                    let i = self.parse_intent_clause()?;
                    self.set_intent(&mut intent, i);
                }
                Some(Kw::Invariant) => {
                    self.bump();
                    invariants.push(self.parse_expr()?);
                }
                _ if matches!(self.peek_kind(), TokenKind::Ident(_) | TokenKind::At) => {
                    let mut attributes = Vec::new();
                    while self.at(&TokenKind::At) {
                        attributes.push(self.parse_attribute()?);
                        self.expect_item_end()?;
                        self.skip_newlines();
                    }
                    let field = self.expect_lower("a field name")?;
                    let ty = self.expect_field_type(&field, "field")?;
                    fields.push(FieldDecl {
                        name: field,
                        ty,
                        attributes,
                    });
                }
                _ => {
                    return Err(self.unexpected(&[
                        "a field (`name: Type`)".to_string(),
                        "an attribute (`@data(...)`)".to_string(),
                        "`invariant`".to_string(),
                        "`intent`".to_string(),
                        format!("`end {}`", name.name),
                    ]));
                }
            }
            self.expect_item_end()?;
        }
        self.expect_decl_end(&name)?;
        Ok(RecordDecl {
            owner,
            name,
            generics,
            intent,
            fields,
            invariants,
        })
    }

    fn parse_enum(&mut self) -> PResult<EnumDecl> {
        self.bump(); // `enum`
        let (owner, name) = self.parse_type_decl_name()?;
        let generics = self.parse_generic_params()?;
        let mut intent = None;
        let mut variants = Vec::new();
        loop {
            self.skip_newlines();
            match self.peek_kw() {
                Some(Kw::End) => break,
                Some(Kw::Intent) => {
                    let i = self.parse_intent_clause()?;
                    self.set_intent(&mut intent, i);
                }
                _ if matches!(self.peek_kind(), TokenKind::Ident(_)) => {
                    variants.push(self.parse_variant()?);
                }
                _ => {
                    return Err(self.unexpected(&[
                        "a variant".to_string(),
                        "`intent`".to_string(),
                        format!("`end {}`", name.name),
                    ]));
                }
            }
            self.expect_item_end()?;
        }
        self.expect_decl_end(&name)?;
        Ok(EnumDecl {
            owner,
            name,
            generics,
            intent,
            variants,
        })
    }

    fn parse_variant(&mut self) -> PResult<Variant> {
        let name = self.expect_upper("a variant name")?;
        let payload = if self.at(&TokenKind::LParen) {
            self.bump();
            let ty = self.with_newlines(false, |p| -> PResult<Type> {
                let ty = p.parse_type()?;
                if p.at(&TokenKind::Comma) {
                    let tok = p.peek().clone();
                    let d = Diagnostic::error(
                        codes::MISPLACED,
                        tok.span,
                        "a variant carries at most one positional value",
                    )
                    .with_help("use named fields instead: `Variant { a: A, b: B }`");
                    return Err(p.report(d));
                }
                p.expect(&TokenKind::RParen)?;
                Ok(ty)
            })?;
            VariantPayload::Positional(ty)
        } else if self.at(&TokenKind::LBrace) {
            self.bump();
            let fields = self.with_newlines(false, |p| -> PResult<Vec<FieldDecl>> {
                let mut fields = Vec::new();
                loop {
                    if p.at(&TokenKind::RBrace) {
                        break;
                    }
                    let field = p.expect_lower("a field name")?;
                    let ty = p.expect_field_type(&field, "field")?;
                    fields.push(FieldDecl {
                        name: field,
                        ty,
                        attributes: Vec::new(),
                    });
                    if !p.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                p.expect(&TokenKind::RBrace)?;
                Ok(fields)
            })?;
            VariantPayload::Fields(fields)
        } else {
            VariantPayload::Unit
        };
        Ok(Variant { name, payload })
    }

    /// `Name` or `Owner.Name` (a nested type, D033).
    fn parse_type_decl_name(&mut self) -> PResult<(Option<Ident>, Ident)> {
        let first = self.expect_upper("a type name")?;
        if self.eat(&TokenKind::Dot) {
            let name = self.expect_upper("a nested type name")?;
            return Ok((Some(first), name));
        }
        Ok((None, first))
    }

    fn parse_type_alias(&mut self) -> PResult<TypeAlias> {
        self.bump(); // `type`
        let (owner, name) = self.parse_type_decl_name()?;
        let generics = self.parse_generic_params()?;
        self.expect(&TokenKind::Eq)?;
        let ty = self.parse_type()?;
        let intent = self.parse_trailing_intent()?;
        Ok(TypeAlias {
            owner,
            name,
            generics,
            ty,
            intent,
        })
    }

    fn parse_const(&mut self) -> PResult<ConstDecl> {
        self.bump(); // `const`
        let name = self.expect_lower("a constant name")?;
        let ty = self.expect_field_type(&name, "constant")?;
        self.expect(&TokenKind::Eq)?;
        let value = self.parse_expr()?;
        let intent = self.parse_trailing_intent()?;
        Ok(ConstDecl {
            name,
            ty,
            value,
            intent,
        })
    }

    // ------------------------------------------------------------ interfaces & impls

    fn parse_interface(&mut self) -> PResult<InterfaceDecl> {
        self.bump(); // `interface`
        let name = self.expect_upper("an interface name")?;
        let generics = self.parse_generic_params()?;
        let mut intent = None;
        let mut methods = Vec::new();
        loop {
            self.skip_newlines();
            match self.peek_kw() {
                Some(Kw::End) => break,
                Some(Kw::Intent) => {
                    let i = self.parse_intent_clause()?;
                    self.set_intent(&mut intent, i);
                }
                Some(Kw::Pub) => {
                    let tok = self.bump();
                    let remove = Span::new(tok.span.lo, self.peek().span.lo);
                    let d = Diagnostic::error(
                        codes::MISPLACED,
                        tok.span,
                        "interface methods are always public",
                    )
                    .with_replacement(remove, "", "remove `pub`");
                    self.report(d);
                    continue;
                }
                Some(Kw::Fn) => {
                    let sig = self.parse_fn_sig(FnContext::Interface)?;
                    self.require_intent("fn", Some(&sig.name), sig.intent.as_ref());
                    if matches!(self.peek_past_newlines(), TokenKind::Kw(Kw::Do)) {
                        self.skip_newlines();
                        let tok = self.bump();
                        let d = Diagnostic::error(
                            codes::MISPLACED,
                            tok.span,
                            "interface methods declare a signature only",
                        )
                        .with_help("move the body into an `impl` block");
                        self.report(d);
                        self.parse_block(&[Kw::End]);
                        self.expect_end(&sig.name.name)?;
                    }
                    methods.push(sig);
                }
                _ => {
                    return Err(self.unexpected(&[
                        "a method signature (`fn`)".to_string(),
                        "`intent`".to_string(),
                        format!("`end {}`", name.name),
                    ]));
                }
            }
            self.expect_item_end()?;
        }
        self.expect_decl_end(&name)?;
        Ok(InterfaceDecl {
            name,
            generics,
            intent,
            methods,
        })
    }

    fn parse_impl(&mut self) -> PResult<ImplDecl> {
        self.bump(); // `impl`
        let generics = self.parse_generic_params()?;
        let first = self.parse_type()?;
        let (interface, target) = if self.eat_kw(Kw::For) {
            (Some(first), self.parse_type()?)
        } else {
            (None, first)
        };
        let mut methods = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_kw(Kw::End) {
                break;
            }
            let public = self.eat_kw(Kw::Pub);
            let external = self.eat_kw(Kw::Extern);
            if !self.at_kw(Kw::Fn) {
                return Err(
                    self.unexpected(&["a method (`fn`)".to_string(), "`end impl`".to_string()])
                );
            }
            let decl = if external {
                self.parse_extern_method()?
            } else {
                self.parse_fn_decl(FnContext::Impl)?
            };
            if public {
                self.require_intent("fn", Some(&decl.sig.name), decl.sig.intent.as_ref());
            }
            methods.push(Method {
                public,
                external,
                decl,
            });
            self.expect_item_end()?;
        }
        self.expect_end("impl")?;
        Ok(ImplDecl {
            generics,
            interface,
            target,
            methods,
        })
    }

    /// `extern fn` inside an `impl`: a signature with an empty body.
    fn parse_extern_method(&mut self) -> PResult<FnDecl> {
        let sig = self.parse_fn_sig(FnContext::Impl)?;
        if matches!(self.peek_past_newlines(), TokenKind::Kw(Kw::Do)) {
            self.skip_newlines();
            let tok = self.bump();
            let d = Diagnostic::error(codes::MISPLACED, tok.span, "an `extern fn` has no body")
                .with_help("remove `extern` to define the method here");
            self.report(d);
            self.parse_block(&[Kw::End]);
            self.expect_end(&sig.name.name)?;
        }
        let body = Block {
            stmts: Vec::new(),
            span: Span::at(sig.span.hi),
        };
        Ok(FnDecl { sig, body })
    }

    fn parse_test(&mut self) -> PResult<TestDecl> {
        let start = self.bump().span; // `test`
        let (name, _) = self.expect_string("the test name (a string)")?;
        let params = if self.at(&TokenKind::LParen) {
            self.parse_params(FnContext::Free)?
        } else {
            Vec::new()
        };
        self.expect_kw(Kw::Do)?;
        let span = self.span_from(start);
        let body = self.parse_block(&[Kw::End]);
        self.expect_end("test")?;
        Ok(TestDecl {
            name,
            params,
            body,
            span,
        })
    }
}
