//! Questions an agent asks about a checked program (M6, `writ query`): what is
//! at a position (expression type, name, definition), every reference to a
//! definition, the callers of a function or method, and the `match`
//! expressions over an enum. Answers come from the reports of `program::check`:
//! the resolver's references, the type checker's method references and
//! expression types. The standard library is searched for definitions only.

use crate::ast::*;
use crate::program::FileReport;
use crate::resolve::Reference;
use crate::span::{LineIndex, Span};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
pub struct Location {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub bytes: [usize; 2],
}

/// What is at a position.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct At {
    /// The innermost expression with a known type, its source text and type.
    pub expression: Option<String>,
    #[serde(rename = "type")]
    pub ty: Option<String>,
    pub expression_at: Option<Location>,
    /// The name at the position, and the DefId it refers to.
    pub name: Option<String>,
    pub target: Option<String>,
    pub definition: Option<Location>,
}

/// A use of a definition, and the function, method or test it is in.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Use {
    pub at: Location,
    pub within: Option<String>,
}

/// A `match` over an enum: the variants its arms name, and whether a
/// wildcard or binding arm covers the others.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MatchSite {
    pub at: Location,
    pub within: Option<String>,
    pub variants: Vec<String>,
    pub catch_all: bool,
}

fn location(r: &FileReport, span: Span) -> Location {
    let pos = LineIndex::new(&r.src).position(span.lo);
    Location {
        file: r.path.clone(),
        line: pos.line,
        col: pos.col,
        bytes: [span.lo, span.hi],
    }
}

/// Every reference of a report: names resolved by the resolver, and method
/// names resolved by the type checker.
fn references(r: &FileReport) -> impl Iterator<Item = &Reference> {
    r.resolution
        .iter()
        .flat_map(|res| res.references.iter())
        .chain(&r.method_refs)
}

/// What is at byte `offset` of `reports[file]`.
pub fn at(reports: &[FileReport], file: usize, offset: usize) -> At {
    let r = &reports[file];
    let inside = |s: &Span| s.lo <= offset && offset < s.hi.max(s.lo + 1);
    let typed = r
        .types
        .iter()
        .filter(|(s, _)| inside(s))
        .min_by_key(|(s, _)| s.hi - s.lo);
    let name = references(r)
        .filter(|x| inside(&x.span))
        .min_by_key(|x| x.span.hi - x.span.lo);
    let (name, target) = match name {
        Some(x) => (Some(x.name.clone()), Some(x.target.0.clone())),
        None => match definition_at(r, offset) {
            Some((n, t)) => (Some(n), Some(t)),
            None => (None, None),
        },
    };
    let definition = target.as_deref().and_then(|t| definition(reports, file, t));
    At {
        expression: typed.map(|(s, _)| r.src[s.lo..s.hi].to_string()),
        ty: typed.map(|(_, t)| t.clone()),
        expression_at: typed.map(|(s, _)| location(r, *s)),
        name,
        target,
        definition,
    }
}

/// The definition whose own name is at `offset`: (name, DefId).
fn definition_at(r: &FileReport, offset: usize) -> Option<(String, String)> {
    let res = r.resolution.as_ref()?;
    let defs = res.defs.iter().map(|d| (&d.name, &d.id, d.span));
    let locals = res.locals.iter().map(|l| (&l.name, &l.id, l.span));
    defs.chain(locals)
        .find(|(_, _, s)| s.lo <= offset && offset < s.hi)
        .map(|(n, id, _)| (n.clone(), id.0.clone()))
}

/// Where `target` is defined: a top-level definition of any module, or a
/// local binding of `reports[file]`.
pub fn definition(reports: &[FileReport], file: usize, target: &str) -> Option<Location> {
    if target.starts_with("local:") {
        let res = reports[file].resolution.as_ref()?;
        let local = res.locals.iter().find(|l| l.id.0 == target)?;
        return Some(location(&reports[file], local.span));
    }
    reports.iter().find_map(|r| {
        let def = r
            .resolution
            .as_ref()?
            .defs
            .iter()
            .find(|d| d.id.0 == target)?;
        Some(location(r, def.span))
    })
}

/// The DefIds a user names: an exact DefId, or every definition with that
/// name (`withdraw`, `Ledger.find` for a method or variant).
pub fn find(reports: &[FileReport], name: &str) -> Vec<String> {
    let dotted = name.replace('.', "::");
    let mut out: Vec<String> = reports
        .iter()
        .filter_map(|r| r.resolution.as_ref())
        .flat_map(|res| res.defs.iter())
        .map(|d| d.id.0.clone())
        .filter(|id| *id == name || id.ends_with(&format!("::{dotted}")))
        .collect();
    out.dedup();
    out
}

/// The functions, methods and tests of a report, with the span they cover.
fn units(r: &FileReport) -> Vec<(Span, String)> {
    let mut out = Vec::new();
    for decl in &r.ast.decls {
        match &decl.kind {
            DeclKind::Fn(f) => out.push((decl.span, f.sig.name.name.clone())),
            DeclKind::Record(d) => out.push((decl.span, d.name.name.clone())),
            DeclKind::Enum(d) => out.push((decl.span, d.name.name.clone())),
            DeclKind::Interface(d) => out.push((decl.span, d.name.name.clone())),
            DeclKind::Const(d) => out.push((decl.span, d.name.name.clone())),
            DeclKind::Test(t) => out.push((decl.span, format!("test \"{}\"", t.name))),
            DeclKind::Impl(imp) => {
                let owner = r
                    .src
                    .get(imp.target.span.lo..imp.target.span.hi)
                    .unwrap_or("?");
                for m in &imp.methods {
                    let span = Span::new(m.decl.sig.name.span.lo, m.decl.body.span.hi);
                    out.push((span, format!("{owner}.{}", m.decl.sig.name.name)));
                }
            }
            _ => {}
        }
    }
    out
}

fn within(units: &[(Span, String)], span: Span) -> Option<String> {
    units
        .iter()
        .filter(|(u, _)| u.lo <= span.lo && span.hi <= u.hi)
        .min_by_key(|(u, _)| u.hi - u.lo)
        .map(|(_, name)| name.clone())
}

/// Every use of `target` outside the standard library, in source order.
pub fn uses(reports: &[FileReport], target: &str) -> Vec<Use> {
    let mut out = Vec::new();
    for r in reports.iter().filter(|r| !r.is_std) {
        let units = units(r);
        let mut found: Vec<&Reference> = references(r).filter(|x| x.target.0 == target).collect();
        found.sort_by_key(|x| x.span.lo);
        for x in found {
            out.push(Use {
                at: location(r, x.span),
                within: within(&units, x.span),
            });
        }
    }
    out
}

/// The calls of `target`: uses where it is the callee.
pub fn callers(reports: &[FileReport], target: &str) -> Vec<Use> {
    let mut out = Vec::new();
    for r in reports.iter().filter(|r| !r.is_std) {
        let mut callees = Vec::new();
        for_each_expr(r, &mut |e| {
            if let ExprKind::Call { callee, .. } = &e.kind {
                callees.push(match &callee.kind {
                    ExprKind::Field { name, .. } => name.span,
                    _ => callee.span,
                });
            }
        });
        let units = units(r);
        let mut found: Vec<&Reference> = references(r)
            .filter(|x| x.target.0 == target && callees.contains(&x.span))
            .collect();
        found.sort_by_key(|x| x.span.lo);
        for x in found {
            out.push(Use {
                at: location(r, x.span),
                within: within(&units, x.span),
            });
        }
    }
    out
}

/// Every `match` with an arm naming a variant of the enum `target`.
pub fn matches(reports: &[FileReport], target: &str) -> Vec<MatchSite> {
    let prefix = format!("{target}::");
    let mut out = Vec::new();
    for r in reports.iter().filter(|r| !r.is_std) {
        let refs: Vec<&Reference> = references(r).collect();
        let units = units(r);
        let mut sites = Vec::new();
        for_each_expr(r, &mut |e| {
            let ExprKind::Match { arms, .. } = &e.kind else {
                return;
            };
            let mut variants = Vec::new();
            let mut catch_all = false;
            for arm in arms {
                let p = arm.pattern.span;
                let named = refs.iter().filter(|x| {
                    p.lo <= x.span.lo
                        && x.span.hi <= p.hi
                        && x.target.0.starts_with(&prefix)
                        && !x.target.0[prefix.len()..].contains("::")
                });
                for x in named {
                    let v = x.target.0[prefix.len()..].to_string();
                    if !variants.contains(&v) {
                        variants.push(v);
                    }
                }
                catch_all |= matches!(
                    arm.pattern.kind,
                    PatternKind::Wildcard | PatternKind::Binding(_)
                ) && arm.guard.is_none();
            }
            if !variants.is_empty() {
                sites.push((e.span, variants, catch_all));
            }
        });
        for (span, variants, catch_all) in sites {
            out.push(MatchSite {
                at: location(r, span),
                within: within(&units, span),
                variants,
                catch_all,
            });
        }
    }
    out
}

/// Every expression in the bodies and contracts of a report.
fn for_each_expr<'r>(r: &'r FileReport, f: &mut impl FnMut(&'r Expr)) {
    let sig = |s: &'r FnSig, f: &mut dyn FnMut(&'r Expr)| {
        for e in s.requires.iter().chain(&s.ensures) {
            e.walk(&mut |x| f(x));
        }
    };
    for decl in &r.ast.decls {
        match &decl.kind {
            DeclKind::Fn(func) => {
                sig(&func.sig, f);
                func.body.walk(f);
            }
            DeclKind::Test(t) => t.body.walk(f),
            DeclKind::Impl(imp) => {
                for m in &imp.methods {
                    sig(&m.decl.sig, f);
                    m.decl.body.walk(f);
                }
            }
            DeclKind::Record(rec) => rec.invariants.iter().for_each(|i| i.walk(f)),
            DeclKind::Const(c) => c.value.walk(f),
            _ => {}
        }
    }
}
