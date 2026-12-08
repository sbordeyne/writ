//! Exhaustiveness of `match`. Deliberately simple: an arm without a guard
//! covers a variant when its pattern is that variant with an irrefutable
//! payload, and covers everything when it is `_` or a binding. A nested
//! refutable payload (`Some(0)`) covers nothing, so the check never misses a
//! case but can ask for an arm that a finer analysis would not need.

use super::env::{Env, Item};
use super::ty::{self, Ty};
use crate::ast::*;
use crate::diagnostic::{Diagnostic, Edit, codes};
use crate::span::Span;

/// E0303 with a fix inserting `case ... then ?` arms, if cases are missing.
pub(crate) fn check(
    env: &Env,
    m: usize,
    scrutinee: &Ty,
    arms: &[MatchArm],
    span: Span,
) -> Option<Diagnostic> {
    let unguarded: Vec<&Pattern> = arms
        .iter()
        .filter(|a| a.guard.is_none())
        .map(|a| &a.pattern)
        .collect();
    if unguarded.iter().any(|p| irrefutable(env, m, p)) {
        return None;
    }
    let missing = missing_cases(env, m, scrutinee, &unguarded)?;
    if missing.is_empty() {
        return None;
    }
    let list: Vec<String> = missing.iter().map(|c| format!("`{c}`")).collect();
    let keyword = Span::new(span.lo, (span.lo + "match".len()).min(span.hi));
    let mut d = Diagnostic::error(
        codes::NON_EXHAUSTIVE,
        keyword,
        format!("`match` does not cover {}", list.join(", ")),
    )
    .with_help("add an arm for each missing case, or a final `case _ then`");
    if let Some(edit) = insert_arms(env.modules[m].src, span, &missing) {
        d = d.with_fix("add the missing arms with `?` bodies", vec![edit]);
    }
    Some(d)
}

/// The cases no arm covers, or `None` when the type is unknown.
fn missing_cases(env: &Env, m: usize, t: &Ty, arms: &[&Pattern]) -> Option<Vec<String>> {
    let Ty::Named(def, _) = t else {
        return None;
    };
    if def.0 == ty::BOOL {
        let covered = |b: bool| {
            arms.iter()
                .any(|p| matches!(&p.kind, PatternKind::Lit { lit: Lit::Bool(x), .. } if *x == b))
        };
        let missing = [true, false]
            .into_iter()
            .filter(|b| !covered(*b))
            .map(|b| b.to_string());
        return Some(missing.collect());
    }
    let Some(Item::Enum { decl, .. }) = env.items.get(def) else {
        return Some(vec!["_".to_string()]);
    };
    let missing = decl
        .variants
        .iter()
        .filter(|v| {
            let id = format!("{}::{}", def.0, v.name.name);
            !arms.iter().any(|p| covers_variant(env, m, p, &id))
        })
        .map(|v| match &v.payload {
            VariantPayload::Unit => v.name.name.clone(),
            VariantPayload::Positional(_) => format!("{}(_)", v.name.name),
            VariantPayload::Fields(_) => format!("{} {{ .. }}", v.name.name),
        })
        .collect();
    Some(missing)
}

fn ctor_def(env: &Env, m: usize, path: &[Ident]) -> Option<String> {
    path.last()
        .and_then(|i| env.def_at(m, i.span))
        .map(|d| d.0.clone())
}

fn covers_variant(env: &Env, m: usize, p: &Pattern, variant: &str) -> bool {
    match &p.kind {
        PatternKind::Ctor { path, payload } => {
            ctor_def(env, m, path).as_deref() == Some(variant)
                && payload_irrefutable(env, m, payload)
        }
        _ => false,
    }
}

fn irrefutable(env: &Env, m: usize, p: &Pattern) -> bool {
    match &p.kind {
        PatternKind::Wildcard | PatternKind::Binding(_) | PatternKind::Error => true,
        PatternKind::Lit { .. } => false,
        PatternKind::Ctor { path, payload } => {
            let is_record = ctor_def(env, m, path)
                .and_then(|d| {
                    env.items
                        .get(&crate::resolve::DefId(d))
                        .map(|i| matches!(i, Item::Record { .. }))
                })
                .unwrap_or(false);
            is_record && payload_irrefutable(env, m, payload)
        }
    }
}

fn payload_irrefutable(env: &Env, m: usize, payload: &CtorPayload) -> bool {
    match payload {
        CtorPayload::None => true,
        CtorPayload::Positional(inner) => irrefutable(env, m, inner),
        CtorPayload::Fields { fields, .. } => {
            fields.iter().all(|f| irrefutable(env, m, &f.pattern))
        }
    }
}

/// Inserts the missing arms just before the `end match` line, at its indentation.
fn insert_arms(src: &str, span: Span, missing: &[String]) -> Option<Edit> {
    let end_at = span.lo + src.get(span.lo..span.hi)?.rfind("end")?;
    let line_start = src[..end_at].rfind('\n').map_or(0, |i| i + 1);
    let indent = &src[line_start..end_at];
    if !indent.chars().all(char::is_whitespace) {
        return None;
    }
    let text: String = missing
        .iter()
        .map(|case| format!("{indent}case {case} then\n{indent}    ?\n"))
        .collect();
    Some(Edit {
        span: Span::at(line_start),
        replacement: text,
    })
}
