//! Capabilities (M3, first part). A capability is a type that implements the
//! marker interface `std.prelude.Capability`; only the standard library
//! declares one, and no Writ code can construct one. So an effect can only
//! reach a function through its parameters, and the signature lists every
//! effect, as long as capabilities are never stored in data (E0400).

use super::env::Env;
use super::ty::Ty;
use crate::ast::*;
use crate::diagnostic::{Diagnostic, codes};
use crate::resolve::DefId;
use crate::span::Span;
use serde::Serialize;
use std::collections::HashSet;

const CAPABILITY: &str = "std.prelude::Capability";

/// One capability parameter of a function.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CapParam {
    pub param: String,
    #[serde(rename = "type")]
    pub ty: String,
    /// The calls that receive this capability, as an argument or a receiver.
    pub passed_to: Vec<String>,
}

/// The capabilities a function receives, which are all the effects it can have.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FnCaps {
    /// `withdraw`, or `Type.method` for a method.
    pub name: String,
    pub span: Span,
    pub capabilities: Vec<CapParam>,
}

pub(crate) fn is_capability(env: &Env, t: &Ty) -> bool {
    matches!(t, Ty::Named(def, _) if env.implements(def, &DefId(CAPABILITY.to_string())))
}

/// True if a capability appears anywhere in `t` (`List<Db.Write>` too).
pub(crate) fn mentions_capability(env: &Env, t: &Ty) -> bool {
    match t {
        Ty::Named(_, args) => {
            is_capability(env, t) || args.iter().any(|a| mentions_capability(env, a))
        }
        Ty::Fn(..) | Ty::Param(..) | Ty::Var(_) | Ty::Error => false,
    }
}

pub(crate) fn check_module(env: &Env, m: usize, diags: &mut Vec<Diagnostic>) -> Vec<FnCaps> {
    let is_std = env.module_names[m].starts_with("std.");
    let referenced: HashSet<&str> = env.modules[m].refs.values().map(|d| d.0.as_str()).collect();
    let mut caps = Vec::new();
    for decl in &env.modules[m].ast.decls {
        match &decl.kind {
            DeclKind::Fn(f) => {
                let mut c = fn_caps(env, m, &f.sig, None, &referenced, true, diags);
                flows(env, m, &f.sig.params, &f.body, &mut c);
                caps.push(c);
                if f.sig.name.name == "main" {
                    check_main(env, m, &f.sig, diags);
                }
            }
            DeclKind::Test(t) => {
                let name = format!("test {}", crate::token::quote(&t.name));
                let mut c = params_caps(env, m, &t.params, name, t.span, &referenced, true, diags);
                flows(env, m, &t.params, &t.body, &mut c);
                caps.push(c);
                only_capabilities(env, m, &t.params, "a test", diags);
            }
            DeclKind::Record(r) => {
                for f in &r.fields {
                    stored(env, m, &f.ty, "a record field", diags);
                }
            }
            DeclKind::Enum(e) => {
                for v in &e.variants {
                    match &v.payload {
                        VariantPayload::Unit => {}
                        VariantPayload::Positional(t) => {
                            stored(env, m, t, "an enum variant", diags)
                        }
                        VariantPayload::Fields(fields) => {
                            fields
                                .iter()
                                .for_each(|f| stored(env, m, &f.ty, "an enum variant", diags));
                        }
                    }
                }
            }
            DeclKind::Const(c) => stored(env, m, &c.ty, "a constant", diags),
            DeclKind::Impl(imp) => {
                let iface = imp.interface.as_ref().and_then(|t| env.head_def(m, t));
                if iface.as_ref().is_some_and(|d| d.0 == CAPABILITY) && !is_std {
                    let d = Diagnostic::error(
                        codes::CAPABILITY_IMPL,
                        imp.interface.as_ref().map_or(imp.target.span, |t| t.span),
                        "only the standard library can declare capabilities",
                    )
                    .with_help("take an existing capability (`Console`, `Env`, `Db.Write`, `Net`, `Clock`, `Fs`, `Random`) as a parameter instead");
                    diags.push(d);
                }
                if iface.as_ref().is_some_and(|d| d.0 == crate::types::ty::NUM) && !is_std {
                    let d = Diagnostic::error(
                        codes::NUM_IMPL,
                        imp.interface.as_ref().map_or(imp.target.span, |t| t.span),
                        "only the standard library implements `Num`: its operators are those of `Int` and `Float`",
                    )
                    .with_help("write named methods (`add`, `times`) for your own number type");
                    diags.push(d);
                }
                let owner = type_name(&imp.target);
                for method in &imp.methods {
                    // A method of an interface keeps the interface's parameters.
                    let warn = iface.is_none() && !method.external;
                    let sig = &method.decl.sig;
                    let mut c = fn_caps(env, m, sig, Some(&owner), &referenced, warn, diags);
                    flows(env, m, &sig.params, &method.decl.body, &mut c);
                    caps.push(c);
                }
            }
            _ => {}
        }
    }
    caps
}

/// E0400 when a capability type is stored in data.
fn stored(env: &Env, m: usize, t: &Type, place: &str, diags: &mut Vec<Diagnostic>) {
    let ty = env.lower(m, t);
    if mentions_capability(env, &ty) {
        let d = Diagnostic::error(
            codes::CAPABILITY_STORED,
            t.span,
            format!("a capability (`{ty}`) cannot be stored in {place}"),
        )
        .with_help("pass capabilities as function parameters, so every signature shows the effects it can have");
        diags.push(d);
    }
}

/// E0402 and E0403: `main` takes only capabilities and returns `Unit`,
/// `Result<Unit, E>` or `Env.Exit`, so its signature is the program's whole
/// authority (D056, D107).
/// The exit status `main` may return.
const ENV_EXIT: &str = "std.env::Env::Exit";

fn check_main(env: &Env, m: usize, sig: &FnSig, diags: &mut Vec<Diagnostic>) {
    only_capabilities(env, m, &sig.params, "`main`", diags);
    let ret = sig.ret.as_ref().map(|t| env.lower(m, t));
    let ok = match &ret {
        None | Some(Ty::Error) => true,
        Some(t) if t.is(super::ty::UNIT) => true,
        Some(t) if t.is(ENV_EXIT) => true,
        Some(Ty::Named(d, args)) => {
            d.0 == super::ty::RESULT
                && args
                    .first()
                    .is_some_and(|a| a.is(super::ty::UNIT) || *a == Ty::Error)
        }
        Some(_) => false,
    };
    if !ok {
        let span = sig.ret.as_ref().map_or(sig.name.span, |t| t.span);
        let d = Diagnostic::error(
            codes::ENTRY_RETURN,
            span,
            "`main` returns `Unit`, `Result<Unit, E>` or `Env.Exit`",
        )
        .with_help("report results through a capability (the console, a file), as the error of a `Result`, or as an exit status with `Env.Exit { code: n }`");
        diags.push(d);
    }
}

/// E0402: the runtime can only supply capabilities to an entry point.
fn only_capabilities(
    env: &Env,
    m: usize,
    params: &[Param],
    what: &str,
    diags: &mut Vec<Diagnostic>,
) {
    for p in params {
        let (span, ok) = match p {
            Param::Named { ty, .. } => (
                ty.span,
                is_capability(env, &env.lower(m, ty)) || env.lower(m, ty) == Ty::Error,
            ),
            Param::SelfParam(span) | Param::VarSelf(span) => (*span, true),
        };
        if !ok {
            let d = Diagnostic::error(
                codes::ENTRY_PARAM,
                span,
                format!("{what} can only take capabilities as parameters"),
            )
            .with_help("the runtime supplies capabilities (`Console`, `Env`, `Db.Write`, `Net`, `Clock`, `Fs`, `Random`); build other values in the body");
            diags.push(d);
        }
    }
}

fn fn_caps(
    env: &Env,
    m: usize,
    sig: &FnSig,
    owner: Option<&str>,
    referenced: &HashSet<&str>,
    warn_unused: bool,
    diags: &mut Vec<Diagnostic>,
) -> FnCaps {
    let name = match owner {
        Some(owner) => format!("{owner}.{}", sig.name.name),
        None => sig.name.name.clone(),
    };
    params_caps(
        env,
        m,
        &sig.params,
        name,
        sig.name.span,
        referenced,
        warn_unused,
        diags,
    )
}

#[allow(clippy::too_many_arguments)]
fn params_caps(
    env: &Env,
    m: usize,
    params: &[Param],
    name: String,
    span: Span,
    referenced: &HashSet<&str>,
    warn_unused: bool,
    diags: &mut Vec<Diagnostic>,
) -> FnCaps {
    let mut capabilities = Vec::new();
    for p in params {
        let Param::Named { name, ty, .. } = p else {
            continue;
        };
        let t = env.lower(m, ty);
        if !mentions_capability(env, &t) {
            continue;
        }
        capabilities.push(CapParam {
            param: name.name.clone(),
            ty: t.to_string(),
            passed_to: Vec::new(),
        });
        let used = referenced.contains(format!("local:{}", name.span.lo).as_str());
        if warn_unused && !used {
            let d = Diagnostic::warning(
                codes::UNUSED_CAPABILITY,
                name.span,
                format!("capability `{}` (`{t}`) is never used", name.name),
            )
            .with_help(
                "remove the parameter: a function should hold no more authority than it uses",
            );
            diags.push(d);
        }
    }
    FnCaps {
        name,
        span,
        capabilities,
    }
}

fn type_name(t: &Type) -> String {
    match &t.kind {
        TypeKind::Named { path, .. } => path
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>()
            .join("."),
        TypeKind::Refined { base, .. } => type_name(base),
        TypeKind::Fn { .. } | TypeKind::Error => "_".to_string(),
    }
}

/// Fills `passed_to`: the calls in `body` that receive each capability
/// parameter directly, as an argument or as the receiver of a method.
fn flows(env: &Env, m: usize, params: &[Param], body: &Block, caps: &mut FnCaps) {
    let ids: Vec<(String, usize)> = params
        .iter()
        .filter_map(|p| match p {
            Param::Named { name, .. } => caps
                .capabilities
                .iter()
                .position(|c| c.param == name.name)
                .map(|i| (format!("local:{}", name.span.lo), i)),
            _ => None,
        })
        .collect();
    if ids.is_empty() {
        return;
    }
    let src = env.modules[m].src;
    let which = |e: &Expr| -> Option<usize> {
        let ExprKind::Name(_) = &e.kind else {
            return None;
        };
        let def = env.def_at(m, e.span)?;
        ids.iter().find(|(id, _)| *id == def.0).map(|(_, i)| *i)
    };
    let mut found: Vec<(usize, String)> = Vec::new();
    walk_block(body, &mut |e| {
        let ExprKind::Call { callee, args } = &e.kind else {
            return;
        };
        let text = src
            .get(callee.span.lo..callee.span.hi)
            .unwrap_or("?")
            .to_string();
        if let ExprKind::Field { base, .. } = &callee.kind
            && let Some(i) = which(base)
        {
            found.push((i, text.clone()));
        }
        for a in args {
            if let Some(i) = which(&a.value) {
                found.push((i, text.clone()));
            }
        }
    });
    for (i, call) in found {
        let list = &mut caps.capabilities[i].passed_to;
        if !list.contains(&call) {
            list.push(call);
        }
    }
}

fn walk_block(b: &Block, f: &mut impl FnMut(&Expr)) {
    for s in &b.stmts {
        match &s.kind {
            StmtKind::Let { value, .. } | StmtKind::Assert(value) | StmtKind::Expr(value) => {
                walk(value, f)
            }
            StmtKind::Assign { target, value } => {
                walk(target, f);
                walk(value, f);
            }
            StmtKind::Return(v) => v.iter().for_each(|v| walk(v, f)),
            StmtKind::While { cond, body, .. } => {
                walk(cond, f);
                walk_block(body, f);
            }
            StmtKind::For { iter, body, .. } => {
                walk(iter, f);
                walk_block(body, f);
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Note(_) => {}
        }
    }
}

/// Calls `f` on `e` and every expression inside it.
fn walk(e: &Expr, f: &mut impl FnMut(&Expr)) {
    f(e);
    match &e.kind {
        ExprKind::List(items) => items.iter().for_each(|i| walk(i, f)),
        ExprKind::Interpolated(parts) => parts.iter().for_each(|p| {
            if let StrPart::Expr(x) = p {
                walk(x, f);
            }
        }),
        ExprKind::Unary { operand, .. } | ExprKind::Try(operand) => walk(operand, f),
        ExprKind::Binary { lhs, rhs, .. } => {
            walk(lhs, f);
            walk(rhs, f);
        }
        ExprKind::Call { callee, args } => {
            walk(callee, f);
            args.iter().for_each(|a| walk(&a.value, f));
        }
        ExprKind::Field { base, .. } => walk(base, f),
        ExprKind::Record { ctor, fields } | ExprKind::With { base: ctor, fields } => {
            walk(ctor, f);
            fields.iter().for_each(|fi| walk(&fi.value, f));
        }
        ExprKind::If {
            branches,
            else_block,
        } => {
            for b in branches {
                walk(&b.cond, f);
                walk_block(&b.body, f);
            }
            if let Some(b) = else_block {
                walk_block(b, f);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            walk(scrutinee, f);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    walk(g, f);
                }
                walk_block(&arm.body, f);
            }
        }
        ExprKind::Lambda { body, .. } => walk_block(body, f),
        ExprKind::Lit(_)
        | ExprKind::Name(_)
        | ExprKind::SelfRef
        | ExprKind::Hole(_)
        | ExprKind::Error => {}
    }
}
