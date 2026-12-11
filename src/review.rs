//! The review surface (M7): a content hash per declaration, and a semantic
//! diff of two versions of a program (`writ hash`, `writ diff`).
//!
//! A declaration's hash covers its AST with spans removed, every reference
//! replaced by the definition it names, and local names replaced by their
//! order of appearance. Reformatting or renaming a local keeps the hash;
//! anything that changes meaning changes it.
//!
//! The diff matches declarations by DefId and says which aspects changed, so
//! a reviewer reads contracts, capabilities and intents rather than code:
//!
//! * `signature`: names, parameters and types, refinements aside;
//! * `contract`: refinements, `requires`, `ensures` and record invariants;
//! * `capabilities`: the capability parameters (every effect it can have);
//! * `intent`, `visibility`, and `body` (the implementation only).
//!
//! `writ doc` renders the same declarations as a Markdown reference of a
//! program's public surface: what each item promises, not how.

use crate::ast::*;
use crate::fmt::{format_fn_sig, format_module};
use crate::program::FileReport;
use crate::query::Location;
use crate::span::{LineIndex, Span};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;

/// What a reviewer needs to know about one declaration.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Declaration {
    /// The DefId: `bank::withdraw`, `bank::MemoryLedger::find`, `bank::test "name"`.
    pub key: String,
    pub kind: &'static str,
    pub public: bool,
    /// Hash of the whole declaration (32 hex digits).
    pub hash: String,
    pub signature: String,
    pub contracts: Vec<String>,
    pub capabilities: Vec<String>,
    pub intent: Option<String>,
    /// Hash of the body (or of a constant's value).
    pub body: String,
    pub at: Location,
}

/// One declaration added, removed or changed between two versions.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Change {
    pub key: String,
    /// `added`, `removed` or `changed`.
    pub status: &'static str,
    /// For a change: `signature`, `contract`, `capabilities`, `intent`,
    /// `visibility`, `body`.
    pub aspects: Vec<&'static str>,
    pub before: Option<Declaration>,
    pub after: Option<Declaration>,
}

/// Every declaration of a checked file, in source order.
pub fn declarations(r: &FileReport) -> Vec<Declaration> {
    let ctx = Ctx::new(r);
    let mut out = Vec::new();
    for decl in &r.ast.decls {
        match &decl.kind {
            DeclKind::Impl(imp) => {
                for m in &imp.methods {
                    let item = Decl {
                        public: m.public,
                        kind: DeclKind::Fn(m.decl.clone()),
                        span: Span::new(m.decl.sig.name.span.lo, m.decl.body.span.hi),
                    };
                    let mut d = ctx.declaration(&item);
                    d.kind = if m.external {
                        "extern method"
                    } else {
                        "method"
                    };
                    let owner = r
                        .src
                        .get(imp.target.span.lo..imp.target.span.hi)
                        .unwrap_or("?");
                    let caps_name = format!("{owner}.{}", m.decl.sig.name.name);
                    d.capabilities = ctx.capabilities(&caps_name);
                    out.push(d);
                }
            }
            _ => out.push(ctx.declaration(decl)),
        }
    }
    out
}

/// The changes from `old` to `new`, by key: removed and changed ones in the
/// old order, then added ones in the new order. The standard library is ignored.
pub fn diff(old: &[FileReport], new: &[FileReport]) -> Vec<Change> {
    let collect = |reports: &[FileReport]| -> Vec<Declaration> {
        reports
            .iter()
            .filter(|r| !r.is_std)
            .flat_map(declarations)
            .collect()
    };
    let (before, after) = (collect(old), collect(new));
    let by_key: HashMap<&str, &Declaration> = after.iter().map(|d| (d.key.as_str(), d)).collect();
    let mut out = Vec::new();
    for b in &before {
        match by_key.get(b.key.as_str()) {
            None => out.push(Change {
                key: b.key.clone(),
                status: "removed",
                aspects: Vec::new(),
                before: Some(b.clone()),
                after: None,
            }),
            Some(a) if a.hash != b.hash || a.public != b.public => out.push(Change {
                key: b.key.clone(),
                status: "changed",
                aspects: aspects(b, a),
                before: Some(b.clone()),
                after: Some((*a).clone()),
            }),
            Some(_) => {}
        }
    }
    for a in &after {
        if !before.iter().any(|b| b.key == a.key) {
            out.push(Change {
                key: a.key.clone(),
                status: "added",
                aspects: Vec::new(),
                before: None,
                after: Some(a.clone()),
            });
        }
    }
    out
}

fn aspects(b: &Declaration, a: &Declaration) -> Vec<&'static str> {
    let mut out = Vec::new();
    if b.signature != a.signature || b.kind != a.kind {
        out.push("signature");
    }
    if b.contracts != a.contracts {
        out.push("contract");
    }
    if b.capabilities != a.capabilities {
        out.push("capabilities");
    }
    if b.intent != a.intent {
        out.push("intent");
    }
    if b.public != a.public {
        out.push("visibility");
    }
    if b.body != a.body || out.is_empty() {
        out.push("body");
    }
    out
}

/// What the hashes are computed from: the report's references and locals.
struct Ctx<'r> {
    r: &'r FileReport,
    refs: HashMap<(usize, usize), String>,
    /// Definition spans of local bindings.
    locals: HashMap<(usize, usize), String>,
    /// Top-level DefIds by the span of their name.
    defs: HashMap<(usize, usize), String>,
}

impl<'r> Ctx<'r> {
    fn new(r: &'r FileReport) -> Self {
        let mut refs = HashMap::new();
        let mut locals = HashMap::new();
        let mut defs = HashMap::new();
        if let Some(res) = &r.resolution {
            for x in res.references.iter().chain(&r.method_refs) {
                refs.insert((x.span.lo, x.span.hi), x.target.0.clone());
            }
            for l in &res.locals {
                locals.insert((l.span.lo, l.span.hi), l.id.0.clone());
            }
            for d in &res.defs {
                defs.insert((d.span.lo, d.span.hi), d.id.0.clone());
            }
        }
        Ctx {
            r,
            refs,
            locals,
            defs,
        }
    }

    fn src(&self, span: Span) -> String {
        let text = self.r.src.get(span.lo..span.hi).unwrap_or("");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn location(&self, span: Span) -> Location {
        let pos = LineIndex::new(&self.r.src).position(span.lo);
        Location {
            file: self.r.path.clone(),
            line: pos.line,
            col: pos.col,
            bytes: [span.lo, span.hi],
        }
    }

    fn capabilities(&self, name: &str) -> Vec<String> {
        self.r
            .caps
            .iter()
            .filter(|c| c.name == name)
            .flat_map(|c| {
                c.capabilities
                    .iter()
                    .map(|p| format!("{}: {}", p.param, p.ty))
            })
            .collect()
    }

    fn declaration(&self, decl: &Decl) -> Declaration {
        let name = decl.kind.name();
        let key = match (&decl.kind, name) {
            (DeclKind::Test(t), _) => {
                format!("{}::test {}", self.r.module, crate::token::quote(&t.name))
            }
            (_, Some(n)) => self
                .defs
                .get(&(n.span.lo, n.span.hi))
                .cloned()
                .unwrap_or_else(|| format!("{}::{}", self.r.module, n.name)),
            (_, None) => format!("{}::?", self.r.module),
        };
        let mut d = Declaration {
            key,
            kind: decl.kind.keyword(),
            public: decl.public,
            hash: self.hash(&serde_json::to_value(decl).unwrap_or_default()),
            signature: String::new(),
            contracts: Vec::new(),
            capabilities: Vec::new(),
            intent: decl.kind.intent().map(|i| i.text.clone()),
            body: String::new(),
            at: self.location(name.map_or(decl.span, |n| n.span)),
        };
        match &decl.kind {
            DeclKind::Fn(f) => {
                self.fn_aspects(&f.sig, &mut d);
                d.body = self.hash(&serde_json::to_value(&f.body).unwrap_or_default());
                d.capabilities = self.capabilities(&f.sig.name.name);
            }
            DeclKind::ExternFn(sig) => self.fn_aspects(sig, &mut d),
            DeclKind::Record(rec) => {
                let mut plain = rec.clone();
                plain.intent = None;
                plain.invariants.clear();
                plain.fields.iter_mut().for_each(|f| f.ty = strip(&f.ty));
                d.signature = shown(DeclKind::Record(plain));
                for f in &rec.fields {
                    if refined(&f.ty) {
                        d.contracts
                            .push(format!("{}: {}", f.name.name, self.src(f.ty.span)));
                    }
                }
                for inv in &rec.invariants {
                    d.contracts
                        .push(format!("invariant {}", self.src(inv.span)));
                }
            }
            DeclKind::Enum(e) => {
                let mut plain = e.clone();
                plain.intent = None;
                for v in &mut plain.variants {
                    match &mut v.payload {
                        VariantPayload::Unit => {}
                        VariantPayload::Positional(t) => *t = strip(t),
                        VariantPayload::Fields(fs) => {
                            fs.iter_mut().for_each(|f| f.ty = strip(&f.ty))
                        }
                    }
                }
                d.signature = shown(DeclKind::Enum(plain));
            }
            DeclKind::Interface(i) => {
                let mut plain = i.clone();
                plain.intent = None;
                for m in &mut plain.methods {
                    *m = plain_sig(m);
                }
                d.signature = shown(DeclKind::Interface(plain));
                for m in &i.methods {
                    let mut clauses = Declaration {
                        contracts: Vec::new(),
                        ..d.clone()
                    };
                    self.fn_aspects(m, &mut clauses);
                    let method = &m.name.name;
                    d.contracts.extend(
                        clauses
                            .contracts
                            .into_iter()
                            .map(|c| format!("{method}: {c}")),
                    );
                }
            }
            DeclKind::TypeAlias(t) => {
                let mut plain = t.clone();
                plain.intent = None;
                plain.ty = strip(&t.ty);
                d.signature = shown(DeclKind::TypeAlias(plain));
                if refined(&t.ty) {
                    d.contracts.push(self.src(t.ty.span));
                }
            }
            DeclKind::Const(c) => {
                let mut plain = c.clone();
                plain.intent = None;
                plain.ty = strip(&c.ty);
                plain.value = Expr {
                    kind: ExprKind::Hole(None),
                    span: c.value.span,
                };
                d.signature = shown(DeclKind::Const(plain));
                if refined(&c.ty) {
                    d.contracts.push(self.src(c.ty.span));
                }
                d.body = self.hash(&serde_json::to_value(&c.value).unwrap_or_default());
            }
            DeclKind::ExternType(t) => {
                let mut plain = t.clone();
                plain.intent = None;
                d.signature = shown(DeclKind::ExternType(plain));
            }
            DeclKind::Test(t) => {
                d.signature = format!("test {}", crate::token::quote(&t.name));
                d.body = self.hash(&serde_json::to_value(&t.body).unwrap_or_default());
                d.capabilities =
                    self.capabilities(&format!("test {}", crate::token::quote(&t.name)));
            }
            DeclKind::Impl(_) => {}
        }
        d
    }

    /// A function's signature without refinements, and its contracts:
    /// refined parameters and result, `requires`, `ensures`.
    fn fn_aspects(&self, sig: &FnSig, d: &mut Declaration) {
        d.signature = format_fn_sig(&plain_sig(sig)).trim().to_string();
        for p in &sig.params {
            if let Param::Named { name, ty, .. } = p
                && refined(ty)
            {
                d.contracts
                    .push(format!("{}: {}", name.name, self.src(ty.span)));
            }
        }
        if let Some(ret) = sig.ret.as_ref().filter(|t| refined(t)) {
            d.contracts.push(format!("-> {}", self.src(ret.span)));
        }
        for r in &sig.requires {
            d.contracts.push(format!("requires {}", self.src(r.span)));
        }
        for e in &sig.ensures {
            d.contracts.push(format!("ensures {}", self.src(e.span)));
        }
        if let Some(e) = &sig.decreases {
            d.contracts.push(format!("decreases {}", self.src(e.span)));
        }
    }

    /// The hash of a serialized AST node, normalized (see the module docs).
    fn hash(&self, v: &Value) -> String {
        let mut locals = Vec::new();
        let normal = self.normalize(v, &mut locals);
        let text = normal.to_string();
        // FNV-1a, 128 bits: stable across runs and Rust versions.
        let mut h: u128 = 0x6c62272e07bb014262b821756295c58d;
        for b in text.bytes() {
            h ^= b as u128;
            h = h.wrapping_mul(0x0000000001000000000000000000013b);
        }
        format!("{h:032x}")
    }

    fn normalize(&self, v: &Value, locals: &mut Vec<String>) -> Value {
        match v {
            Value::Array(items) => {
                Value::Array(items.iter().map(|x| self.normalize(x, locals)).collect())
            }
            // A bare span, such as the one of `self`.
            Value::Object(map)
                if map.len() == 2 && map.contains_key("lo") && map.contains_key("hi") =>
            {
                Value::Null
            }
            Value::Object(map) => {
                let span = map.get("span").and_then(|s| {
                    Some((
                        s.get("lo")?.as_u64()? as usize,
                        s.get("hi")?.as_u64()? as usize,
                    ))
                });
                let mut out = serde_json::Map::new();
                for (k, x) in map {
                    if k != "span" {
                        out.insert(k.clone(), self.normalize(x, locals));
                    }
                }
                let target = span.and_then(|s| self.refs.get(&s).or_else(|| self.locals.get(&s)));
                if let Some(target) = target {
                    if target.starts_with("local:") {
                        let index = match locals.iter().position(|l| l == target) {
                            Some(i) => i,
                            None => {
                                locals.push(target.clone());
                                locals.len() - 1
                            }
                        };
                        let canonical = Value::String(format!("#{index}"));
                        if out.get("name").is_some_and(Value::is_string) {
                            out.insert("name".into(), canonical.clone());
                        }
                        if let Some(Value::Object(kind)) = out.get_mut("kind")
                            && kind.get("name").is_some_and(Value::is_string)
                        {
                            kind.insert("name".into(), canonical);
                        }
                    } else {
                        out.insert("ref".into(), Value::String(target.clone()));
                    }
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }
}

/// A declaration as `writ fmt` prints it.
fn shown(kind: DeclKind) -> String {
    let decl = Decl {
        public: false,
        kind,
        span: Span::default(),
    };
    let module = Module {
        uses: Vec::new(),
        decls: vec![decl],
    };
    format_module(&module).trim().to_string()
}

/// A signature without clauses, intent or refinements.
fn plain_sig(sig: &FnSig) -> FnSig {
    let mut plain = sig.clone();
    plain.requires.clear();
    plain.ensures.clear();
    plain.decreases = None;
    plain.intent = None;
    for p in &mut plain.params {
        if let Param::Named { ty, .. } = p {
            *ty = strip(ty);
        }
    }
    plain.ret = plain.ret.as_ref().map(strip);
    plain
}

fn refined(t: &Type) -> bool {
    match &t.kind {
        TypeKind::Refined { .. } => true,
        TypeKind::Named { args, .. } => args.iter().any(refined),
        TypeKind::Fn { params, ret } => params.iter().any(refined) || refined(ret),
        TypeKind::Error => false,
    }
}

/// `t` with every refinement removed.
fn strip(t: &Type) -> Type {
    let kind = match &t.kind {
        TypeKind::Refined { base, .. } => return strip(base),
        TypeKind::Named { path, args } => TypeKind::Named {
            path: path.clone(),
            args: args.iter().map(strip).collect(),
        },
        TypeKind::Fn { params, ret } => TypeKind::Fn {
            params: params.iter().map(strip).collect(),
            ret: Box::new(strip(ret)),
        },
        TypeKind::Error => TypeKind::Error,
    };
    Type { kind, span: t.span }
}

/// The contracts, capabilities and intent of a declaration, one per line.
fn review_lines(d: &Declaration) -> Vec<String> {
    let mut out = vec![format!("signature  {}", d.signature.replace('\n', " "))];
    out.extend(d.contracts.iter().map(|x| format!("contract   {x}")));
    out.extend(d.capabilities.iter().map(|x| format!("capability {x}")));
    out.extend(d.intent.iter().map(|x| format!("intent     {x}")));
    out
}

/// A change's header (`~ fn bank::withdraw: contract, body`) and its lines:
/// removed ones prefixed `- `, added ones `+ `, the contents of an added or
/// removed declaration with two spaces.
fn change_lines(c: &Change) -> (String, Vec<String>) {
    let decl = c.after.as_ref().or(c.before.as_ref());
    let kind = decl.map_or("", |d| d.kind);
    let sign = match c.status {
        "added" => "+",
        "removed" => "-",
        _ => "~",
    };
    let aspects = match c.aspects.is_empty() {
        true => String::new(),
        false => format!(": {}", c.aspects.join(", ")),
    };
    let header = format!("{sign} {kind} {}{aspects}", c.key);
    let lines = match (&c.before, &c.after) {
        (Some(b), Some(a)) => {
            let (old, new) = (review_lines(b), review_lines(a));
            let removed = old
                .iter()
                .filter(|l| !new.contains(l))
                .map(|l| format!("- {l}"));
            let added = new
                .iter()
                .filter(|l| !old.contains(l))
                .map(|l| format!("+ {l}"));
            removed.chain(added).collect()
        }
        (Some(d), None) | (None, Some(d)) => review_lines(d)
            .into_iter()
            .skip(1)
            .map(|l| format!("  {l}"))
            .collect(),
        (None, None) => Vec::new(),
    };
    (header, lines)
}

/// The changes for a terminal.
pub fn text(changes: &[Change]) -> String {
    if changes.is_empty() {
        return "no semantic change\n".to_string();
    }
    let mut out = String::new();
    for c in changes {
        let (header, lines) = change_lines(c);
        out.push_str(&header);
        out.push('\n');
        for l in lines {
            out.push_str(&format!("    {l}\n"));
        }
    }
    out
}

/// The changes as a Markdown comment for a pull request: a summary table,
/// then the contracts, capabilities and intents that changed.
pub fn markdown(changes: &[Change]) -> String {
    if changes.is_empty() {
        return "**Writ review:** no semantic change.\n".to_string();
    }
    let mut out = format!(
        "### Writ review: {} declaration{} changed\n\n| | Declaration | What changed |\n|---|---|---|\n",
        changes.len(),
        if changes.len() == 1 { "" } else { "s" }
    );
    for c in changes {
        let what = match c.status {
            "changed" => c.aspects.join(", "),
            other => other.to_string(),
        };
        let sign = match c.status {
            "added" => "➕",
            "removed" => "➖",
            _ => "✏️",
        };
        out.push_str(&format!("| {sign} | `{}` | {what} |\n", c.key));
    }
    for c in changes {
        let (_, lines) = change_lines(c);
        if lines.is_empty() {
            continue;
        }
        out.push_str(&format!("\n**`{}`**\n\n```diff\n", c.key));
        for l in lines {
            out.push_str(&l);
            out.push('\n');
        }
        out.push_str("```\n");
    }
    out
}

/// The public surface of `reports` as Markdown, module by module: each
/// public declaration's intent, signature, contracts and capabilities, then
/// the tests that exercise the module. The standard library is left out.
pub fn document(reports: &[FileReport]) -> String {
    let mut out = String::new();
    for r in reports.iter().filter(|r| !r.is_std) {
        let decls = declarations(r);
        out.push_str(&format!("# `{}`\n\n_{}_\n\n", r.module, r.path));
        let public: Vec<&Declaration> = decls.iter().filter(|d| d.public).collect();
        if public.is_empty() {
            out.push_str("Nothing public.\n\n");
        }
        for d in public {
            let name = d.key.split_once("::").map_or(d.key.as_str(), |(_, n)| n);
            out.push_str(&format!(
                "## `{}` ({})\n\n",
                name.replace("::", "."),
                d.kind
            ));
            if let Some(intent) = &d.intent {
                out.push_str(&format!("{intent}\n\n"));
            }
            out.push_str(&format!("```writ\n{}\n```\n\n", d.signature.trim_end()));
            if !d.contracts.is_empty() {
                out.push_str("**Contract**\n\n");
                for c in &d.contracts {
                    out.push_str(&format!("* `{c}`\n"));
                }
                out.push('\n');
            }
            if d.kind.contains("fn") || d.kind.contains("method") {
                if d.capabilities.is_empty() {
                    out.push_str("**Capabilities:** none: it has no effects.\n\n");
                } else {
                    out.push_str(&format!(
                        "**Capabilities:** {}\n\n",
                        d.capabilities
                            .iter()
                            .map(|c| format!("`{c}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
        }
        let tests: Vec<&Declaration> = decls.iter().filter(|d| d.kind == "test").collect();
        if !tests.is_empty() {
            out.push_str(&format!("## Tests ({})\n\n", tests.len()));
            for t in tests {
                let name = t
                    .key
                    .split_once("::test ")
                    .map_or(t.key.as_str(), |(_, n)| n);
                out.push_str(&format!("* {name}\n"));
            }
            out.push('\n');
        }
    }
    out
}
