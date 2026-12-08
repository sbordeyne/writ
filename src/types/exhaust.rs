//! Exhaustiveness and reachability of `match`, by the usefulness algorithm
//! (Maranget, "Warnings for pattern matching"). Patterns are reduced to
//! constructors applied to sub-patterns: enum variants, records (one
//! constructor), `true` / `false`, and literals of infinite types. A missing
//! case is reported as a concrete witness such as `Some(false)`; an arm that
//! no value can reach is reported as unreachable.

use super::env::{Env, Item};
use super::ty::{self, Ty};
use crate::ast::*;
use crate::diagnostic::{Diagnostic, Edit, codes};
use crate::resolve::DefId;
use crate::span::Span;

/// At most this many missing cases are listed and inserted by the fix.
const MAX_WITNESSES: usize = 8;

#[derive(Clone, Debug, PartialEq)]
enum Ctor {
    /// An enum variant or a record.
    Def(DefId),
    Bool(bool),
    /// A literal of a type with infinitely many values.
    Lit(String),
}

#[derive(Clone, Debug)]
enum Pat {
    Wild,
    Ctor(Ctor, Vec<Pat>),
}

type Row = Vec<Pat>;

struct Cx<'e, 'a> {
    env: &'e Env<'a>,
    m: usize,
}

/// E0303 (with a fix inserting the missing arms) and W0300 (unreachable arms).
pub(crate) fn check(
    env: &Env,
    m: usize,
    scrutinee: &Ty,
    arms: &[MatchArm],
    span: Span,
) -> Vec<Diagnostic> {
    if !scrutinee.is_known() {
        return Vec::new();
    }
    let cx = Cx { env, m };
    let tys = vec![scrutinee.clone()];
    let mut diags = Vec::new();
    let mut rows: Vec<Row> = Vec::new();
    for arm in arms {
        let row = vec![cx.lower(&arm.pattern, scrutinee)];
        if !cx.useful(&rows, &row, &tys) {
            let d = Diagnostic::warning(codes::UNREACHABLE_ARM, arm.pattern.span, "this arm can never match")
                .with_help("the arms above already cover every value it matches: remove it or reorder the arms");
            diags.push(d);
        }
        if arm.guard.is_none() {
            rows.push(row);
        }
    }
    let mut missing: Vec<String> = Vec::new();
    while missing.len() < MAX_WITNESSES {
        let Some(witness) = cx.witness(&rows, &tys) else {
            break;
        };
        missing.push(cx.show(&witness[0]));
        rows.push(witness);
    }
    if missing.is_empty() {
        return diags;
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
    diags.push(d);
    diags
}

impl Cx<'_, '_> {
    // ------------------------------------------------------------ patterns

    fn def_of(&self, path: &[Ident]) -> Option<DefId> {
        path.last()
            .and_then(|i| self.env.def_at(self.m, i.span))
            .cloned()
    }

    /// The constructor's sub-pattern types, for a value of type `t`.
    fn arg_types(&self, def: &DefId, t: &Ty) -> Vec<Ty> {
        let Ty::Named(owner, args) = t else {
            return Vec::new();
        };
        let map = self.env.subst_for(owner, args);
        match self.env.items.get(def) {
            Some(Item::Variant {
                module,
                decl,
                index,
                ..
            }) => match &decl.variants[*index].payload {
                VariantPayload::Unit => Vec::new(),
                VariantPayload::Positional(p) => vec![self.env.lower(*module, p).subst(&map)],
                VariantPayload::Fields(_) => self.field_types(def, &map),
            },
            Some(Item::Record { .. }) => self.field_types(def, &map),
            _ => Vec::new(),
        }
    }

    fn field_types(&self, def: &DefId, map: &std::collections::HashMap<String, Ty>) -> Vec<Ty> {
        self.env
            .fields(def)
            .unwrap_or_default()
            .into_iter()
            .map(|(_, t)| t.subst(map))
            .collect()
    }

    fn lower(&self, p: &Pattern, t: &Ty) -> Pat {
        match &p.kind {
            PatternKind::Wildcard | PatternKind::Binding(_) | PatternKind::Error => Pat::Wild,
            PatternKind::Lit {
                lit: Lit::Bool(b), ..
            } => Pat::Ctor(Ctor::Bool(*b), Vec::new()),
            PatternKind::Lit { negative, lit } => {
                let text = match lit {
                    Lit::Int(s) | Lit::Float(s) => s.replace('_', ""),
                    Lit::Str(s) => format!("{s:?}"),
                    Lit::Bool(_) => unreachable!("handled above"),
                };
                let sign = if *negative { "-" } else { "" };
                Pat::Ctor(Ctor::Lit(format!("{sign}{text}")), Vec::new())
            }
            PatternKind::Ctor { path, payload } => {
                let Some(def) = self.def_of(path) else {
                    return Pat::Wild;
                };
                let tys = self.arg_types(&def, t);
                let args = match payload {
                    CtorPayload::None => vec![Pat::Wild; tys.len()],
                    CtorPayload::Positional(inner) => {
                        vec![self.lower(inner, tys.first().unwrap_or(&Ty::Error))]
                    }
                    CtorPayload::Fields { fields, .. } => {
                        let names: Vec<String> = self
                            .env
                            .fields(&def)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(n, _)| n)
                            .collect();
                        names
                            .iter()
                            .zip(&tys)
                            .map(|(n, ft)| match fields.iter().find(|f| f.name.name == *n) {
                                Some(f) => self.lower(&f.pattern, ft),
                                None => Pat::Wild,
                            })
                            .collect()
                    }
                };
                Pat::Ctor(Ctor::Def(def), args)
            }
        }
    }

    /// Every constructor of `t` with its sub-pattern types, or `None` for a
    /// type with infinitely many values (`Int`, `String`...).
    fn ctors(&self, t: &Ty) -> Option<Vec<(Ctor, Vec<Ty>)>> {
        let Ty::Named(def, _) = t else {
            return None;
        };
        if def.0 == ty::BOOL {
            return Some(vec![
                (Ctor::Bool(true), Vec::new()),
                (Ctor::Bool(false), Vec::new()),
            ]);
        }
        match self.env.items.get(def)? {
            Item::Enum { decl, .. } => Some(
                decl.variants
                    .iter()
                    .map(|v| {
                        let id = DefId(format!("{}::{}", def.0, v.name.name));
                        let tys = self.arg_types(&id, t);
                        (Ctor::Def(id), tys)
                    })
                    .collect(),
            ),
            Item::Record { .. } => Some(vec![(Ctor::Def(def.clone()), self.arg_types(def, t))]),
            _ => None,
        }
    }

    // ------------------------------------------------------------ matrix operations

    /// Rows whose first pattern can match `ctor`, with its arguments spliced in.
    fn specialize(&self, rows: &[Row], ctor: &Ctor, arity: usize) -> Vec<Row> {
        rows.iter()
            .filter_map(|row| {
                let (head, rest) = row.split_first()?;
                let mut out = match head {
                    Pat::Wild => vec![Pat::Wild; arity],
                    Pat::Ctor(c, args) if c == ctor => args.clone(),
                    Pat::Ctor(..) => return None,
                };
                out.extend_from_slice(rest);
                Some(out)
            })
            .collect()
    }

    /// Rows whose first pattern is a wildcard, without it.
    fn default_rows(&self, rows: &[Row]) -> Vec<Row> {
        rows.iter()
            .filter(|row| matches!(row.first(), Some(Pat::Wild)))
            .map(|row| row[1..].to_vec())
            .collect()
    }

    fn head_ctors(&self, rows: &[Row]) -> Vec<Ctor> {
        let mut out: Vec<Ctor> = Vec::new();
        for row in rows {
            if let Some(Pat::Ctor(c, _)) = row.first()
                && !out.contains(c)
            {
                out.push(c.clone());
            }
        }
        out
    }

    /// True if some value matched by `q` is matched by no row.
    fn useful(&self, rows: &[Row], q: &Row, tys: &[Ty]) -> bool {
        let Some((head, rest)) = q.split_first() else {
            return rows.is_empty();
        };
        let rest_tys = &tys[1..];
        match head {
            Pat::Ctor(c, args) => {
                let sub = self.sub_types(c, args.len(), &tys[0]);
                let spec = self.specialize(rows, c, args.len());
                let mut q2 = args.clone();
                q2.extend_from_slice(rest);
                self.useful(&spec, &q2, &concat(&sub, rest_tys))
            }
            Pat::Wild => {
                let present = self.head_ctors(rows);
                match self.ctors(&tys[0]) {
                    Some(all) if all.iter().all(|(c, _)| present.contains(c)) => {
                        all.iter().any(|(c, sub)| {
                            let spec = self.specialize(rows, c, sub.len());
                            let mut q2 = vec![Pat::Wild; sub.len()];
                            q2.extend_from_slice(rest);
                            self.useful(&spec, &q2, &concat(sub, rest_tys))
                        })
                    }
                    _ => self.useful(&self.default_rows(rows), &rest.to_vec(), rest_tys),
                }
            }
        }
    }

    /// A vector of patterns that no row matches, if there is one.
    fn witness(&self, rows: &[Row], tys: &[Ty]) -> Option<Row> {
        let Some((t, rest_tys)) = tys.split_first() else {
            return rows.is_empty().then(Vec::new);
        };
        let present = self.head_ctors(rows);
        let all = self.ctors(t);
        if let Some(all) = &all
            && all.iter().all(|(c, _)| present.contains(c))
        {
            for (c, sub) in all {
                let spec = self.specialize(rows, c, sub.len());
                if let Some(w) = self.witness(&spec, &concat(sub, rest_tys)) {
                    let (args, rest) = w.split_at(sub.len());
                    let mut out = vec![Pat::Ctor(c.clone(), args.to_vec())];
                    out.extend_from_slice(rest);
                    return Some(out);
                }
            }
            return None;
        }
        let w = self.witness(&self.default_rows(rows), rest_tys)?;
        let head = match all.and_then(|all| all.into_iter().find(|(c, _)| !present.contains(c))) {
            Some((c, sub)) => Pat::Ctor(c, vec![Pat::Wild; sub.len()]),
            None => Pat::Wild,
        };
        let mut out = vec![head];
        out.extend(w);
        Some(out)
    }

    fn sub_types(&self, c: &Ctor, arity: usize, t: &Ty) -> Vec<Ty> {
        match c {
            Ctor::Def(def) => {
                let mut tys = self.arg_types(def, t);
                tys.resize(arity, Ty::Error);
                tys
            }
            Ctor::Bool(_) | Ctor::Lit(_) => Vec::new(),
        }
    }

    // ------------------------------------------------------------ witnesses as text

    /// A witness written as a pattern that can be pasted into a `case`.
    fn show(&self, p: &Pat) -> String {
        match p {
            Pat::Wild => "_".to_string(),
            Pat::Ctor(Ctor::Bool(b), _) => b.to_string(),
            Pat::Ctor(Ctor::Lit(text), _) => text.clone(),
            Pat::Ctor(Ctor::Def(def), args) => {
                let name = def.0.rsplit("::").next().unwrap_or(&def.0).to_string();
                match self.env.fields(def) {
                    Some(fields) => {
                        let named: Vec<String> = fields
                            .iter()
                            .zip(args)
                            .filter(|(_, a)| !matches!(a, Pat::Wild))
                            .map(|((n, _), a)| format!("{n}: {}", self.show(a)))
                            .collect();
                        if named.is_empty() {
                            format!("{name} {{ .. }}")
                        } else {
                            format!("{name} {{ {}, .. }}", named.join(", "))
                        }
                    }
                    None => match args.as_slice() {
                        [] => name,
                        [inner] => format!("{name}({})", self.show(inner)),
                        _ => format!("{name}(_)"),
                    },
                }
            }
        }
    }
}

fn concat(a: &[Ty], b: &[Ty]) -> Vec<Ty> {
    a.iter().chain(b).cloned().collect()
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
