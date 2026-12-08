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
}

/// The capabilities a function receives, which are all the effects it can have.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FnCaps {
    /// `withdraw`, or `Type.method` for a method.
    pub name: String,
    pub span: Span,
    pub capabilities: Vec<CapParam>,
}

fn is_capability(env: &Env, t: &Ty) -> bool {
    matches!(t, Ty::Named(def, _) if env.implements(def, &DefId(CAPABILITY.to_string())))
}

/// True if a capability appears anywhere in `t` (`List<Db.Write>` too).
fn mentions_capability(env: &Env, t: &Ty) -> bool {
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
                caps.push(fn_caps(env, m, &f.sig, None, &referenced, true, diags));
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
                    .with_help("take an existing capability (`Db.Write`, `Net`, `Clock`, `Fs`, `Random`) as a parameter instead");
                    diags.push(d);
                }
                let owner = type_name(&imp.target);
                for method in &imp.methods {
                    // A method of an interface keeps the interface's parameters.
                    let warn = iface.is_none() && !method.external;
                    caps.push(fn_caps(
                        env,
                        m,
                        &method.decl.sig,
                        Some(&owner),
                        &referenced,
                        warn,
                        diags,
                    ));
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

fn fn_caps(
    env: &Env,
    m: usize,
    sig: &FnSig,
    owner: Option<&str>,
    referenced: &HashSet<&str>,
    warn_unused: bool,
    diags: &mut Vec<Diagnostic>,
) -> FnCaps {
    let mut capabilities = Vec::new();
    for p in &sig.params {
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
    let name = match owner {
        Some(owner) => format!("{owner}.{}", sig.name.name),
        None => sig.name.name.clone(),
    };
    FnCaps {
        name,
        span: sig.name.span,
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
