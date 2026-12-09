//! Static verification of contracts (M5). Each obligation (an `ensures`, a
//! result refinement, a callee's precondition at a call site, a loop
//! invariant, an `assert`) is translated to SMT-LIB and given to an SMT
//! solver: the negated goal is unsatisfiable when the obligation holds, and a
//! model is a counterexample.
//!
//! Bodies are executed symbolically: every `let`, `var` and assignment gives a
//! new SMT symbol, `if` merges its branches with `ite`, `return` sets a "done"
//! flag and a return value, and a loop is cut at its invariants: they must hold
//! on entry and be preserved by one iteration from any state that satisfies
//! them; after the loop, only the invariants and the negated condition are
//! known. Calls are verified modularly: a call's result is assumed to satisfy
//! the callee's contract, and the callee's preconditions become obligations.
//!
//! Supported for now: `Int` and `Bool` values (aliases included), `let`,
//! `var`, assignment, `if`, `while`, `for` over a range, `return`, `assert`,
//! arithmetic, comparisons, logic, constants and calls.

use crate::ast::*;
use crate::resolve::DefId;
use crate::span::Span;
use crate::types::env::{Env, Item};
use crate::types::ty;
use serde::Serialize;
use std::collections::HashMap;
use std::io::Write;
use std::process::{Command, Stdio};

/// One thing to prove.
#[derive(Clone, Debug, Serialize)]
pub struct Obligation {
    pub function: String,
    /// `ensures`, `result refinement`, `precondition of <callee>`,
    /// `loop invariant on entry`, `loop invariant preserved`, or `assert`.
    pub kind: String,
    /// The source text of the property.
    pub text: String,
    pub span: Span,
    /// The SMT-LIB script; empty when the function is unsupported.
    pub smt: String,
    pub status: Status,
    /// Constructors of the datatypes in `smt`, to print counterexamples as
    /// Writ values: (SMT name, Writ name, field names; `0` for positional).
    #[serde(skip)]
    pub(crate) ctors: Vec<(String, String, Vec<String>)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, serde::Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    /// Not solved yet (or no solver).
    Pending,
    Proved,
    /// A counterexample: values of the parameters.
    Failed {
        counterexample: Vec<(String, String)>,
    },
    Unknown {
        reason: String,
    },
    Unsupported {
        reason: String,
    },
}

#[derive(Clone, PartialEq, Debug)]
enum Sort {
    Int,
    Bool,
    /// A record or enum, as an SMT datatype of this name.
    Data(String),
}

impl Sort {
    fn smt(&self) -> String {
        match self {
            Sort::Int => "Int".to_string(),
            Sort::Bool => "Bool".to_string(),
            Sort::Data(name) => name.clone(),
        }
    }
}

/// One constructor of a datatype: a record, or a variant of an enum.
#[derive(Clone, Debug)]
struct Ctor {
    /// The record's or variant's DefId.
    def: String,
    name: String,
    /// (field name, selector, sort); a positional payload is field `0`.
    fields: Vec<(String, String, Sort)>,
}

#[derive(Clone, Debug)]
struct Datatype {
    name: String,
    ctors: Vec<Ctor>,
}

type T<X> = Result<X, String>;

/// Builds the obligations of every function of `module`.
pub(crate) fn obligations(env: &Env, module: usize) -> Vec<Obligation> {
    let mut out = Vec::new();
    for decl in &env.modules[module].ast.decls {
        if let DeclKind::Fn(f) = &decl.kind {
            out.extend(Body::new(env, module, f).obligations());
        }
    }
    out
}

/// The symbolic state at a point of the body.
#[derive(Clone, Default)]
struct State {
    /// SMT term of each local binding id (`local:<offset>`).
    vars: HashMap<String, String>,
    /// True once the body has returned on the current path; `None` is false.
    done: Option<String>,
    /// The value returned, when `done`.
    ret: Option<String>,
}

/// An obligation found inside the body: (kind, text, span, goal).
type Goal = (String, String, Span, String);

/// What the translation of one function collects.
struct Body<'e, 'a> {
    env: &'e Env<'a>,
    m: usize,
    f: &'a FnDecl,
    /// Declarations shared by every obligation.
    decls: Vec<String>,
    /// Facts assumed by every obligation, guarded by their path where needed.
    assumptions: Vec<String>,
    /// Obligations found while executing the body.
    goals: Vec<Goal>,
    /// Guards of the enclosing branches and loop iterations.
    path: Vec<String>,
    fresh: usize,
    state: State,
    /// Sort of each declared symbol.
    sorts: HashMap<String, Sort>,
    /// What `result` stands for: the function's result, or a call's result.
    result_sym: String,
    /// Datatypes declared so far, by the DefId of their record or enum.
    datatypes: HashMap<String, Datatype>,
    /// Datatypes being declared, to detect recursive types.
    declaring: Vec<String>,
    /// What `self` stands for while a record invariant is translated.
    self_term: Option<(String, Sort)>,
}

impl<'e, 'a> Body<'e, 'a> {
    fn new(env: &'e Env<'a>, m: usize, f: &'a FnDecl) -> Self {
        Body {
            env,
            m,
            f,
            decls: Vec::new(),
            assumptions: Vec::new(),
            goals: Vec::new(),
            path: Vec::new(),
            fresh: 0,
            state: State::default(),
            sorts: HashMap::new(),
            result_sym: "result".to_string(),
            datatypes: HashMap::new(),
            declaring: Vec::new(),
            self_term: None,
        }
    }

    fn src_in(&self, m: usize, span: Span) -> String {
        self.env.modules[m]
            .src
            .get(span.lo..span.hi)
            .unwrap_or("?")
            .to_string()
    }

    fn src(&self, span: Span) -> String {
        self.src_in(self.m, span)
    }

    fn obligation(
        &self,
        kind: &str,
        text: String,
        span: Span,
        smt: String,
        status: Status,
    ) -> Obligation {
        let ctors = self
            .datatypes
            .values()
            .flat_map(|d| d.ctors.iter())
            .map(|c| {
                let name = c.def.rsplit("::").next().unwrap_or(&c.def).to_string();
                let fields = c.fields.iter().map(|(n, _, _)| n.clone()).collect();
                (c.name.clone(), name, fields)
            })
            .collect();
        Obligation {
            function: self.f.sig.name.name.clone(),
            kind: kind.to_string(),
            text,
            span,
            smt,
            status,
            ctors,
        }
    }

    /// Every obligation of the function, or one `unsupported` entry per
    /// contract when the function falls outside the supported fragment.
    fn obligations(mut self) -> Vec<Obligation> {
        let sig = &self.f.sig;
        let mut contracts: Vec<(&str, String, Span)> = Vec::new();
        if let Some(ret) = &sig.ret
            && has_refinement(self.env, self.m, ret)
        {
            contracts.push(("result refinement", self.src(ret.span), ret.span));
        }
        for e in &sig.ensures {
            contracts.push(("ensures", self.src(e.span), e.span));
        }
        if let Err(reason) = self.build() {
            return contracts
                .into_iter()
                .map(|(kind, text, span)| {
                    let status = Status::Unsupported {
                        reason: reason.clone(),
                    };
                    self.obligation(kind, text, span, String::new(), status)
                })
                .collect();
        }
        let base = (self.decls.clone(), self.assumptions.clone());
        let mut out = Vec::new();
        for (kind, text, span) in contracts {
            let goal = if kind == "ensures" {
                let e = sig
                    .ensures
                    .iter()
                    .find(|e| e.span == span)
                    .expect("an ensures clause");
                self.with_scratch(|s| s.expr(e))
            } else {
                let ret = sig.ret.as_ref().expect("a return type");
                self.with_scratch(|s| s.constraints(s.m, ret, "result").map(|c| and(&c)))
            };
            let (smt, status) = match goal {
                Ok((goal, decls, assumptions)) => {
                    (script(&base, &decls, &assumptions, &goal), Status::Pending)
                }
                Err(reason) => (String::new(), Status::Unsupported { reason }),
            };
            out.push(self.obligation(kind, text, span, smt, status));
        }
        for (kind, text, span, goal) in &self.goals {
            let smt = script(&base, &[], &[], goal);
            out.push(self.obligation(kind, text.clone(), *span, smt, Status::Pending));
        }
        out
    }

    /// Runs a translation that may add declarations and assumptions of its own
    /// (calls inside an `ensures`), returning them separately.
    fn with_scratch(
        &mut self,
        f: impl FnOnce(&mut Self) -> T<String>,
    ) -> T<(String, Vec<String>, Vec<String>)> {
        let (d, a) = (self.decls.len(), self.assumptions.len());
        let r = f(self);
        let extra_decls = self.decls.split_off(d);
        let extra_assumptions = self.assumptions.split_off(a);
        r.map(|g| (g, extra_decls, extra_assumptions))
    }

    /// Declares the parameters, assumes their refinements and `requires`, and
    /// defines `result` by executing the body.
    fn build(&mut self) -> T<()> {
        let sig = &self.f.sig;
        if !sig.generics.is_empty() {
            return Err("generic function".to_string());
        }
        for p in &sig.params {
            let Param::Named { name, ty, mutable } = p else {
                return Err("method".to_string());
            };
            if *mutable {
                return Err("`var` parameter".to_string());
            }
            let sort = self.sort_of(ty)?;
            let sym = format!("v_{}", name.name);
            self.declare(&sym, sort.clone());
            self.state
                .vars
                .insert(format!("local:{}", name.span.lo), sym.clone());
            for c in self.constraints(self.m, ty, &sym)? {
                self.assumptions.push(c);
            }
            let facts = self.validity(&sym, &sort, 0)?;
            self.assumptions.extend(facts);
        }
        for r in &sig.requires {
            let c = self.expr(r)?;
            self.assumptions.push(c);
        }
        let ret_sort = match &sig.ret {
            Some(t) => self.sort_of(t)?,
            None => return Err("returns `Unit`".to_string()),
        };
        let value = self.exec(&self.f.body)?;
        let result = match (&self.state.done, &self.state.ret, value) {
            (Some(done), Some(ret), Some(v)) => format!("(ite {done} {ret} {v})"),
            (_, Some(ret), None) => ret.clone(),
            (None, _, Some(v)) | (Some(_), None, Some(v)) => v,
            (_, None, None) => return Err("body does not end with an expression".to_string()),
        };
        self.decls.push(format!(
            "(define-fun result () {} {result})",
            ret_sort.smt()
        ));
        Ok(())
    }

    fn declare(&mut self, sym: &str, sort: Sort) {
        self.decls
            .push(format!("(declare-const {sym} {})", sort.smt()));
        self.sorts.insert(sym.to_string(), sort);
    }

    /// A new symbol defined as `value`.
    fn define(&mut self, base: &str, sort: Sort, value: &str) -> String {
        self.fresh += 1;
        let sym = format!("{base}_{}", self.fresh);
        self.decls
            .push(format!("(define-fun {sym} () {} {value})", sort.smt()));
        self.sorts.insert(sym.clone(), sort);
        sym
    }

    fn sort_of(&mut self, t: &Type) -> T<Sort> {
        let ty = self.env.lower(self.m, t);
        self.ty_sort(&ty)
    }

    fn ty_sort(&mut self, t: &ty::Ty) -> T<Sort> {
        match t {
            t if t.is(ty::INT) => Ok(Sort::Int),
            t if t.is(ty::BOOL) => Ok(Sort::Bool),
            ty::Ty::Named(def, args) if args.is_empty() => match self.env.items.get(def) {
                Some(Item::Record { .. } | Item::Enum { .. }) => {
                    self.datatype(&def.0).map(Sort::Data)
                }
                _ => Err(format!("type `{t}`")),
            },
            ty::Ty::Named(..) => Err(format!("generic type `{t}`")),
            other => Err(format!("type `{other}`")),
        }
    }

    /// Declares the datatype of a record or enum (and of its fields first).
    fn datatype(&mut self, def: &str) -> T<String> {
        if let Some(d) = self.datatypes.get(def) {
            return Ok(d.name.clone());
        }
        let id = DefId(def.to_string());
        let short = ty::short_name(&id).replace('.', "_");
        if self.declaring.iter().any(|d| d == def) {
            return Err(format!("recursive type `{short}`"));
        }
        self.declaring.push(def.to_string());
        let name = format!("D_{short}");
        let ctors = self.ctors(&id, &name);
        self.declaring.pop();
        let ctors = ctors?;
        let parts: Vec<String> = ctors
            .iter()
            .map(|c| {
                let fields: Vec<String> = c
                    .fields
                    .iter()
                    .map(|(_, sel, sort)| format!(" ({sel} {})", sort.smt()))
                    .collect();
                format!("({}{})", c.name, fields.concat())
            })
            .collect();
        self.decls.push(format!(
            "(declare-datatypes (({name} 0)) (({})))",
            parts.join(" ")
        ));
        self.datatypes.insert(
            def.to_string(),
            Datatype {
                name: name.clone(),
                ctors,
            },
        );
        Ok(name)
    }

    fn ctors(&mut self, id: &DefId, name: &str) -> T<Vec<Ctor>> {
        match self.env.items.get(id) {
            Some(Item::Record { module, decl }) => {
                if !decl.generics.is_empty() {
                    return Err(format!("generic record `{}`", decl.name.name));
                }
                let mut fields = Vec::new();
                for f in &decl.fields {
                    let sort = self.ty_sort(&self.env.lower(*module, &f.ty))?;
                    fields.push((
                        f.name.name.clone(),
                        format!("{name}__{}", f.name.name),
                        sort,
                    ));
                }
                Ok(vec![Ctor {
                    def: id.0.clone(),
                    name: format!("{name}__mk"),
                    fields,
                }])
            }
            Some(Item::Enum { module, decl }) => {
                if !decl.generics.is_empty() {
                    return Err(format!("generic enum `{}`", decl.name.name));
                }
                let mut out = Vec::new();
                for v in &decl.variants {
                    let ctor = format!("{name}__{}", v.name.name);
                    let mut fields = Vec::new();
                    match &v.payload {
                        VariantPayload::Unit => {}
                        VariantPayload::Positional(t) => {
                            let sort = self.ty_sort(&self.env.lower(*module, t))?;
                            fields.push(("0".to_string(), format!("{ctor}__0"), sort));
                        }
                        VariantPayload::Fields(fs) => {
                            for f in fs {
                                let sort = self.ty_sort(&self.env.lower(*module, &f.ty))?;
                                fields.push((
                                    f.name.name.clone(),
                                    format!("{ctor}__{}", f.name.name),
                                    sort,
                                ));
                            }
                        }
                    }
                    out.push(Ctor {
                        def: format!("{}::{}", id.0, v.name.name),
                        name: ctor,
                        fields,
                    });
                }
                Ok(out)
            }
            _ => Err("type".to_string()),
        }
    }

    /// The constructor of a record or variant, and its datatype's sort.
    fn ctor_of(&mut self, def: &str) -> T<(Ctor, Sort)> {
        let owner = match self.env.items.get(&DefId(def.to_string())) {
            Some(Item::Variant { enum_id, .. }) => enum_id.0.clone(),
            Some(Item::Record { .. }) => def.to_string(),
            _ => return Err("constructor".to_string()),
        };
        let name = self.datatype(&owner)?;
        let ctor = self.datatypes[&owner]
            .ctors
            .iter()
            .find(|c| c.def == def)
            .cloned()
            .ok_or("constructor")?;
        Ok((ctor, Sort::Data(name)))
    }

    fn datatype_by_sort(&self, sort: &Sort) -> Option<Datatype> {
        let Sort::Data(name) = sort else {
            return None;
        };
        self.datatypes.values().find(|d| d.name == *name).cloned()
    }

    /// What every value of `sort` satisfies: field refinements and record
    /// invariants, for `term` and the records inside it.
    fn validity(&mut self, term: &str, sort: &Sort, depth: usize) -> T<Vec<String>> {
        let Some(dt) = self.datatype_by_sort(sort) else {
            return Ok(Vec::new());
        };
        if depth > 3 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for ctor in &dt.ctors {
            let id = DefId(ctor.def.clone());
            let (module, fields, invariants): (usize, Vec<&'a FieldDecl>, Vec<&'a Expr>) =
                match self.env.items.get(&id) {
                    Some(Item::Record { module, decl }) => (
                        *module,
                        decl.fields.iter().collect(),
                        decl.invariants.iter().collect(),
                    ),
                    Some(Item::Variant {
                        module,
                        decl,
                        index,
                        ..
                    }) => match &decl.variants[*index].payload {
                        VariantPayload::Fields(fs) => (*module, fs.iter().collect(), Vec::new()),
                        _ => continue,
                    },
                    _ => continue,
                };
            let mut facts = Vec::new();
            for f in fields {
                let Some((_, sel, fsort)) = ctor
                    .fields
                    .iter()
                    .find(|(n, _, _)| *n == f.name.name)
                    .cloned()
                else {
                    continue;
                };
                let sub = format!("({sel} {term})");
                facts.extend(self.constraints(module, &f.ty, &sub)?);
                facts.extend(self.validity(&sub, &fsort, depth + 1)?);
            }
            if !invariants.is_empty() {
                let saved_self = self.self_term.replace((term.to_string(), sort.clone()));
                let saved_m = std::mem::replace(&mut self.m, module);
                let translated: T<Vec<String>> = invariants.iter().map(|i| self.expr(i)).collect();
                self.m = saved_m;
                self.self_term = saved_self;
                facts.extend(translated?);
            }
            if facts.is_empty() {
                continue;
            }
            if dt.ctors.len() == 1 {
                out.extend(facts);
            } else {
                out.push(format!(
                    "(=> ((_ is {}) {term}) {})",
                    ctor.name,
                    and(&facts)
                ));
            }
        }
        Ok(out)
    }

    /// The condition under which the current point is reached.
    fn guard(&self) -> String {
        let mut parts = self.path.clone();
        if let Some(done) = &self.state.done {
            parts.push(format!("(not {done})"));
        }
        and(&parts)
    }

    fn goal(&mut self, kind: &str, text: String, span: Span, fact: &str) {
        let goal = format!("(=> {} {fact})", self.guard());
        self.goals.push((kind.to_string(), text, span, goal));
    }

    // ------------------------------------------------------------ refinements

    /// The refinements on `t` (through aliases), as SMT facts about `subject`.
    fn constraints(&mut self, m: usize, t: &'a Type, subject: &str) -> T<Vec<String>> {
        match &t.kind {
            TypeKind::Refined { base, refinement } => {
                let mut out = self.constraints(m, base, subject)?;
                out.push(self.refinement(m, refinement, subject)?);
                Ok(out)
            }
            TypeKind::Named { path, .. } => {
                let def = path
                    .iter()
                    .rev()
                    .find_map(|i| self.env.def_at(m, i.span))
                    .cloned();
                match def.as_ref().and_then(|d| self.env.items.get(d)) {
                    Some(Item::Alias { module, decl }) => {
                        self.constraints(*module, &decl.ty, subject)
                    }
                    _ => Ok(Vec::new()),
                }
            }
            _ => Ok(Vec::new()),
        }
    }

    fn refinement(&mut self, m: usize, r: &'a Refinement, subject: &str) -> T<String> {
        let saved = self.m;
        self.m = m;
        let out = match &r.kind {
            RefinementKind::Compare { op, value } => self
                .expr(value)
                .map(|v| format!("({} {subject} {v})", cmp(*op))),
            RefinementKind::Range { lo, hi } => match (self.expr(lo), self.expr(hi)) {
                (Ok(lo), Ok(hi)) => Ok(format!("(and (>= {subject} {lo}) (< {subject} {hi}))")),
                (Err(e), _) | (_, Err(e)) => Err(e),
            },
            RefinementKind::Predicate { name, .. } => Err(format!("predicate `{}`", name.name)),
            RefinementKind::Not(inner) => self
                .refinement(m, inner, subject)
                .map(|c| format!("(not {c})")),
            RefinementKind::All(items) | RefinementKind::Any(items) => {
                let op = if matches!(r.kind, RefinementKind::All(_)) {
                    "and"
                } else {
                    "or"
                };
                let parts: T<Vec<String>> = items
                    .iter()
                    .map(|i| self.refinement(m, i, subject))
                    .collect();
                parts.map(|p| format!("({op} {})", p.join(" ")))
            }
        };
        self.m = saved;
        out
    }

    // ------------------------------------------------------------ statements

    /// Executes a block; returns the value of its last expression, if any.
    fn exec(&mut self, b: &'a Block) -> T<Option<String>> {
        let mut value = None;
        for (i, s) in b.stmts.iter().enumerate() {
            let last = i + 1 == b.stmts.len();
            value = None;
            match &s.kind {
                StmtKind::Let { name, value: v, .. } => {
                    let term = self.expr(v)?;
                    let sort = self.sort_of_expr(v)?;
                    let sym = self.define("l", sort, &term);
                    self.state
                        .vars
                        .insert(format!("local:{}", name.span.lo), sym);
                }
                StmtKind::Assign { target, value: v } => {
                    let ExprKind::Name(_) = &target.kind else {
                        return Err("assignment to a field".to_string());
                    };
                    let id = self
                        .env
                        .def_at(self.m, target.span)
                        .ok_or("unresolved name")?
                        .0
                        .clone();
                    let term = self.expr(v)?;
                    let sort = self.sort_of_expr(v)?;
                    let sym = self.define("l", sort, &term);
                    self.state.vars.insert(id, sym);
                }
                StmtKind::Return(Some(e)) => {
                    let v = self.expr(e)?;
                    let g = self.guard();
                    let previous = self.state.ret.clone().unwrap_or_else(|| v.clone());
                    self.state.ret = Some(format!("(ite {g} {v} {previous})"));
                    self.state.done = Some(match &self.state.done {
                        Some(done) => format!("(or {done} {g})"),
                        None => g,
                    });
                }
                StmtKind::Return(None) => return Err("`return` without a value".to_string()),
                StmtKind::While {
                    cond,
                    invariants,
                    body,
                } => self.while_loop(cond, invariants, body)?,
                StmtKind::For {
                    var,
                    iter,
                    invariants,
                    body,
                } => self.for_loop(var.as_ref(), iter, invariants, body)?,
                StmtKind::Assert(e) => {
                    let c = self.expr(e)?;
                    self.goal("assert", self.src(e.span), e.span, &c);
                    self.assumptions.push(format!("(=> {} {c})", self.guard()));
                }
                StmtKind::Note(_) => {}
                StmtKind::Break | StmtKind::Continue => {
                    return Err("`break` or `continue`".to_string());
                }
                StmtKind::Expr(e) => {
                    let v = self.expr(e)?;
                    if last {
                        value = Some(v);
                    }
                }
            }
        }
        Ok(value)
    }

    /// Ids of the variables a block assigns, directly or in nested blocks.
    fn assigned(&self, b: &Block, out: &mut Vec<String>) {
        for s in &b.stmts {
            match &s.kind {
                StmtKind::Assign { target, .. } => {
                    if let Some(def) = self.env.def_at(self.m, target.span)
                        && !out.contains(&def.0)
                    {
                        out.push(def.0.clone());
                    }
                }
                StmtKind::While { body, .. } | StmtKind::For { body, .. } => {
                    self.assigned(body, out)
                }
                StmtKind::Expr(e) | StmtKind::Let { value: e, .. } => self.assigned_in(e, out),
                _ => {}
            }
        }
    }

    fn assigned_in(&self, e: &Expr, out: &mut Vec<String>) {
        if let ExprKind::If {
            branches,
            else_block,
        } = &e.kind
        {
            branches.iter().for_each(|b| self.assigned(&b.body, out));
            if let Some(b) = else_block {
                self.assigned(b, out);
            }
        }
    }

    /// Replaces the listed variables by fresh, unconstrained symbols.
    fn havoc(&mut self, ids: &[String]) {
        for id in ids {
            let Some(current) = self.state.vars.get(id).cloned() else {
                continue;
            };
            let sort = self.sorts.get(&current).cloned().unwrap_or(Sort::Int);
            self.fresh += 1;
            let sym = format!("h_{}", self.fresh);
            self.declare(&sym, sort);
            self.state.vars.insert(id.clone(), sym);
        }
    }

    fn invariants_now(&mut self, invariants: &'a [Expr]) -> T<Vec<String>> {
        invariants.iter().map(|i| self.expr(i)).collect()
    }

    /// A loop, cut at its invariants. `step` runs after each iteration of the
    /// body (the counter increment of a `for`).
    fn loop_at(
        &mut self,
        cond: &dyn Fn(&mut Self) -> T<String>,
        implicit: &dyn Fn(&mut Self) -> T<Vec<String>>,
        invariants: &'a [Expr],
        body: &'a Block,
        counter: Option<String>,
        bind: &dyn Fn(&mut Self),
    ) -> T<()> {
        for inv in invariants {
            let c = self.expr(inv)?;
            self.goal("loop invariant on entry", self.src(inv.span), inv.span, &c);
        }
        let mut modified = Vec::new();
        self.assigned(body, &mut modified);
        if let Some(c) = &counter {
            modified.push(c.clone());
        }
        let entry = self.state.clone();

        // Preservation: one iteration from any state satisfying the invariants.
        self.havoc(&modified);
        let mut assumed = self.invariants_now(invariants)?;
        assumed.extend(implicit(self)?);
        let c = cond(self)?;
        self.path.push(and(&assumed));
        self.path.push(c);
        bind(self);
        self.exec(body)?;
        if self.state.done != entry.done {
            return Err("`return` inside a loop".to_string());
        }
        if let Some(counter) = &counter {
            let current = self.state.vars[counter].clone();
            let next = self.define("l", Sort::Int, &format!("(+ {current} 1)"));
            self.state.vars.insert(counter.clone(), next);
        }
        for inv in invariants {
            let c = self.expr(inv)?;
            self.goal("loop invariant preserved", self.src(inv.span), inv.span, &c);
        }
        self.path.truncate(self.path.len() - 2);

        // After the loop: only the invariants and the negated condition are known.
        self.state = entry;
        self.havoc(&modified);
        let mut known = self.invariants_now(invariants)?;
        known.extend(implicit(self)?);
        known.push(format!("(not {})", cond(self)?));
        self.assumptions
            .push(format!("(=> {} {})", self.guard(), and(&known)));
        Ok(())
    }

    fn while_loop(&mut self, cond: &'a Expr, invariants: &'a [Expr], body: &'a Block) -> T<()> {
        let cond_fn = move |s: &mut Self| s.expr(cond);
        let none = |_: &mut Self| -> T<Vec<String>> { Ok(Vec::new()) };
        self.loop_at(&cond_fn, &none, invariants, body, None, &|_| {})
    }

    /// `for x in lo..hi` is a counter loop from `lo` to `hi`, with the implicit
    /// invariant `lo <= counter <= hi` (or `counter == lo` for an empty range).
    fn for_loop(
        &mut self,
        var: Option<&'a Ident>,
        iter: &'a Expr,
        invariants: &'a [Expr],
        body: &'a Block,
    ) -> T<()> {
        let ExprKind::Binary {
            op: BinOp::Range,
            lhs,
            rhs,
        } = &iter.kind
        else {
            return Err("`for` over something other than a range".to_string());
        };
        let (lo, hi) = (self.expr(lhs)?, self.expr(rhs)?);
        let counter = format!("counter:{}", iter.span.lo);
        let start = self.define("l", Sort::Int, &lo);
        self.state.vars.insert(counter.clone(), start);
        let (c1, c2, c3) = (counter.clone(), counter.clone(), counter.clone());
        let (lo2, hi1, hi2) = (lo.clone(), hi.clone(), hi.clone());
        let cond =
            move |s: &mut Self| -> T<String> { Ok(format!("(< {} {hi1})", s.state.vars[&c1])) };
        let implicit = move |s: &mut Self| -> T<Vec<String>> {
            let c = &s.state.vars[&c2];
            Ok(vec![
                format!("(>= {c} {lo2})"),
                format!("(or (<= {c} {hi2}) (= {c} {lo2}))"),
            ])
        };
        let var_id = var
            .filter(|v| v.name != "_")
            .map(|v| format!("local:{}", v.span.lo));
        let bind = move |s: &mut Self| {
            if let Some(id) = &var_id {
                let c = s.state.vars[&c3].clone();
                s.state.vars.insert(id.clone(), c);
            }
        };
        self.loop_at(&cond, &implicit, invariants, body, Some(counter), &bind)
    }

    // ------------------------------------------------------------ expressions

    /// Sort of a value, from literals, operators, variables, callees,
    /// constructors and fields.
    fn sort_of_expr(&mut self, e: &'a Expr) -> T<Sort> {
        Ok(match &e.kind {
            ExprKind::Lit(Lit::Bool(_)) => Sort::Bool,
            ExprKind::Unary {
                op: UnaryOp::Not, ..
            } => Sort::Bool,
            ExprKind::Binary { op, .. }
                if op.is_comparison() || matches!(op, BinOp::And | BinOp::Or | BinOp::Implies) =>
            {
                Sort::Bool
            }
            ExprKind::Name(_) => {
                let def = self
                    .env
                    .def_at(self.m, e.span)
                    .ok_or("unresolved name")?
                    .clone();
                if def.0 == "builtin::result" {
                    let ret = self.f.sig.ret.as_ref().ok_or("`result`")?;
                    return self.sort_of(ret);
                }
                if let Some(Item::Variant { .. }) = self.env.items.get(&def) {
                    return Ok(self.ctor_of(&def.0)?.1);
                }
                if let Some(Item::Const { module, decl }) = self.env.items.get(&def) {
                    let t = self.env.lower(*module, &decl.ty);
                    return self.ty_sort(&t);
                }
                let sym = self.state.vars.get(&def.0);
                sym.and_then(|s| self.sorts.get(s))
                    .cloned()
                    .unwrap_or(Sort::Int)
            }
            ExprKind::SelfRef => self
                .self_term
                .as_ref()
                .map(|(_, s)| s.clone())
                .ok_or("`self`")?,
            ExprKind::Field { base, name } => {
                if let Some(def) = self.env.def_at(self.m, name.span).cloned() {
                    return Ok(self.ctor_of(&def.0)?.1);
                }
                let base_sort = self.sort_of_expr(base)?;
                let dt = self.datatype_by_sort(&base_sort).ok_or("field access")?;
                let field = dt
                    .ctors
                    .first()
                    .and_then(|c| c.fields.iter().find(|(n, _, _)| *n == name.name));
                field.map(|(_, _, s)| s.clone()).ok_or("field access")?
            }
            ExprKind::Record { ctor, .. } => {
                let span = match &ctor.kind {
                    ExprKind::Field { name, .. } => name.span,
                    _ => ctor.span,
                };
                let def = self
                    .env
                    .def_at(self.m, span)
                    .cloned()
                    .ok_or("constructor")?;
                self.ctor_of(&def.0)?.1
            }
            ExprKind::With { base, .. } => self.sort_of_expr(base)?,
            ExprKind::If { branches, .. } => {
                match branches.first().and_then(|b| b.body.stmts.last()) {
                    Some(Stmt {
                        kind: StmtKind::Expr(v),
                        ..
                    }) => self.sort_of_expr(v)?,
                    _ => Sort::Int,
                }
            }
            ExprKind::Match { arms, .. } => match arms.first().and_then(|a| a.body.stmts.last()) {
                Some(Stmt {
                    kind: StmtKind::Expr(v),
                    ..
                }) => self.sort_of_expr(v)?,
                _ => Sort::Int,
            },
            ExprKind::Call { callee, .. } => {
                let def = self
                    .env
                    .def_at(self.m, callee.span)
                    .cloned()
                    .ok_or("call of something that is not a function")?;
                match self.env.items.get(&def) {
                    Some(Item::Variant { .. }) => self.ctor_of(&def.0)?.1,
                    Some(Item::Fn { module, sig }) => match &sig.ret {
                        Some(t) => {
                            let t = self.env.lower(*module, t);
                            self.ty_sort(&t)?
                        }
                        None => return Err("call of a function returning `Unit`".to_string()),
                    },
                    _ => Sort::Int,
                }
            }
            _ => Sort::Int,
        })
    }

    fn expr(&mut self, e: &'a Expr) -> T<String> {
        match &e.kind {
            ExprKind::Lit(Lit::Int(t)) => {
                let digits = t.replace('_', "");
                if digits.starts_with("0x") || digits.starts_with("0b") {
                    return Err("hexadecimal or binary literal".to_string());
                }
                Ok(digits)
            }
            ExprKind::Lit(Lit::Bool(b)) => Ok(b.to_string()),
            ExprKind::Name(_) => {
                let def = self
                    .env
                    .def_at(self.m, e.span)
                    .ok_or("unresolved name")?
                    .clone();
                if def.0 == "builtin::result" {
                    return Ok(self.result_sym.clone());
                }
                if let Some(term) = self.state.vars.get(&def.0) {
                    return Ok(term.clone());
                }
                self.item_term(&def, e.span)
            }
            ExprKind::SelfRef => match &self.self_term {
                Some((term, _)) => Ok(term.clone()),
                None => Err("`self`".to_string()),
            },
            ExprKind::Field { base, name } => {
                if let Some(def) = self.env.def_at(self.m, name.span).cloned() {
                    return self.item_term(&def, name.span);
                }
                let b = self.expr(base)?;
                let sort = self.sort_of_expr(base)?;
                let selector = self
                    .datatype_by_sort(&sort)
                    .filter(|d| d.ctors.len() == 1)
                    .and_then(|d| {
                        d.ctors[0]
                            .fields
                            .iter()
                            .find(|(n, _, _)| *n == name.name)
                            .map(|(_, sel, _)| sel.clone())
                    });
                match selector {
                    Some(sel) => Ok(format!("({sel} {b})")),
                    None => Err("field or method access".to_string()),
                }
            }
            ExprKind::Record { ctor, fields } => {
                let span = match &ctor.kind {
                    ExprKind::Field { name, .. } => name.span,
                    _ => ctor.span,
                };
                let def = self
                    .env
                    .def_at(self.m, span)
                    .cloned()
                    .ok_or("constructor")?;
                let (c, sort) = self.ctor_of(&def.0)?;
                let mut values = Vec::new();
                for (field, _, _) in &c.fields {
                    let init = fields
                        .iter()
                        .find(|f| f.name.name == *field)
                        .ok_or("missing field")?;
                    values.push(self.expr(&init.value)?);
                }
                let term = apply(&c.name, &values);
                self.construction_goal(&term, &sort, e.span)?;
                Ok(term)
            }
            ExprKind::With { base, fields } => {
                let b = self.expr(base)?;
                let sort = self.sort_of_expr(base)?;
                let dt = self
                    .datatype_by_sort(&sort)
                    .filter(|d| d.ctors.len() == 1)
                    .ok_or("`with` on a non-record")?;
                let c = &dt.ctors[0];
                let mut values = Vec::new();
                for (field, sel, _) in &c.fields {
                    match fields.iter().find(|f| f.name.name == *field) {
                        Some(init) => values.push(self.expr(&init.value)?),
                        None => values.push(format!("({sel} {b})")),
                    }
                }
                let term = apply(&c.name, &values);
                self.construction_goal(&term, &sort, e.span)?;
                Ok(term)
            }
            ExprKind::Unary { op, operand } => {
                let x = self.expr(operand)?;
                Ok(match op {
                    UnaryOp::Neg => format!("(- {x})"),
                    UnaryOp::Not => format!("(not {x})"),
                })
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let (a, b) = (self.expr(lhs)?, self.expr(rhs)?);
                Ok(match op {
                    BinOp::Implies => format!("(=> {a} {b})"),
                    BinOp::And => format!("(and {a} {b})"),
                    BinOp::Or => format!("(or {a} {b})"),
                    BinOp::Eq => format!("(= {a} {b})"),
                    BinOp::Ne => format!("(not (= {a} {b}))"),
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        format!("({} {a} {b})", cmp(*op))
                    }
                    BinOp::Add => format!("(+ {a} {b})"),
                    BinOp::Sub => format!("(- {a} {b})"),
                    BinOp::Mul => format!("(* {a} {b})"),
                    BinOp::Div => tdiv(&a, &b),
                    BinOp::Rem => format!("(- {a} (* {b} {}))", tdiv(&a, &b)),
                    BinOp::Range => return Err("range".to_string()),
                })
            }
            ExprKind::If {
                branches,
                else_block,
            } => self.if_expr(branches, else_block.as_ref()),
            ExprKind::Call { callee, args } => self.call(e, callee, args),
            ExprKind::Lit(_) => Err("non-numeric literal".to_string()),
            ExprKind::Match { scrutinee, arms } => self.match_expr(scrutinee, arms),
            ExprKind::Hole(_) => Err("typed hole".to_string()),
            _ => Err(format!("`{}`", self.src(e.span))),
        }
    }

    fn if_expr(&mut self, branches: &'a [IfBranch], else_block: Option<&'a Block>) -> T<String> {
        let mut arms = Vec::new();
        for b in branches {
            let c = self.expr(&b.cond)?;
            arms.push((c, &b.body));
        }
        self.merge_branches(arms, else_block)
    }

    /// `match` on `Int`, `Bool` or literals: literal, `_` and binding patterns,
    /// with guards. The last arm is the default (the type checker made the
    /// `match` exhaustive).
    fn match_expr(&mut self, scrutinee: &'a Expr, arms: &'a [MatchArm]) -> T<String> {
        let s = self.expr(scrutinee)?;
        let sort = self.sort_of_expr(scrutinee)?;
        let mut conds = Vec::new();
        for arm in arms {
            let (mut c, bindings) = self.pattern(&arm.pattern, &s, &sort)?;
            for (id, term, sort) in bindings {
                let sym = self.define("l", sort, &term);
                self.state.vars.insert(id, sym);
            }
            if let Some(g) = &arm.guard {
                c = format!("(and {c} {})", self.expr(g)?);
            }
            conds.push((c, &arm.body));
        }
        let default = conds.pop().map(|(_, body)| body);
        self.merge_branches(conds, default)
    }

    /// The condition under which `term` matches `p`, and the bindings it makes.
    #[allow(clippy::type_complexity)]
    fn pattern(
        &mut self,
        p: &'a Pattern,
        term: &str,
        sort: &Sort,
    ) -> T<(String, Vec<(String, String, Sort)>)> {
        Ok(match &p.kind {
            PatternKind::Wildcard | PatternKind::Error => ("true".to_string(), Vec::new()),
            PatternKind::Binding(_) => (
                "true".to_string(),
                vec![(
                    format!("local:{}", p.span.lo),
                    term.to_string(),
                    sort.clone(),
                )],
            ),
            PatternKind::Lit { negative, lit } => {
                let v = match lit {
                    Lit::Int(t) => t.replace('_', ""),
                    Lit::Bool(b) => b.to_string(),
                    _ => return Err("pattern on a non-numeric literal".to_string()),
                };
                let v = if *negative { format!("(- {v})") } else { v };
                (format!("(= {term} {v})"), Vec::new())
            }
            PatternKind::Ctor { path, payload } => {
                let def = path
                    .last()
                    .and_then(|i| self.env.def_at(self.m, i.span))
                    .cloned()
                    .ok_or("constructor")?;
                let (c, _) = self.ctor_of(&def.0)?;
                let is_variant = matches!(self.env.items.get(&def), Some(Item::Variant { .. }));
                let mut conds = Vec::new();
                if is_variant {
                    conds.push(format!("((_ is {}) {term})", c.name));
                }
                let mut bindings = Vec::new();
                let subs: Vec<(&'a Pattern, &str)> = match payload {
                    CtorPayload::None => Vec::new(),
                    CtorPayload::Positional(inner) => vec![(inner, "0")],
                    CtorPayload::Fields { fields, .. } => fields
                        .iter()
                        .map(|f| (&f.pattern, f.name.name.as_str()))
                        .collect(),
                };
                for (sub, field) in subs {
                    let (_, sel, fsort) = c
                        .fields
                        .iter()
                        .find(|(n, _, _)| n == field)
                        .cloned()
                        .ok_or("field")?;
                    let (cond, b) = self.pattern(sub, &format!("({sel} {term})"), &fsort)?;
                    if cond != "true" {
                        conds.push(cond);
                    }
                    bindings.extend(b);
                }
                (and(&conds), bindings)
            }
        })
    }

    /// A name that is an item: a constant's value or a unit variant.
    fn item_term(&mut self, def: &DefId, span: Span) -> T<String> {
        match self.env.items.get(def) {
            Some(Item::Const { module, decl }) => {
                let saved = std::mem::replace(&mut self.m, *module);
                let v = self.expr(&decl.value);
                self.m = saved;
                v
            }
            Some(Item::Variant { .. }) => {
                let (c, _) = self.ctor_of(&def.0)?;
                if c.fields.is_empty() {
                    Ok(c.name)
                } else {
                    Err(format!("`{}` used as a value", self.src(span)))
                }
            }
            _ => Err(format!("`{}`", self.src(span))),
        }
    }

    /// Building a record or variant must establish its field refinements and invariants.
    fn construction_goal(&mut self, term: &str, sort: &Sort, span: Span) -> T<()> {
        let facts = self.validity(term, sort, 0)?;
        if !facts.is_empty() {
            self.goal("record invariants", self.src(span), span, &and(&facts));
        }
        Ok(())
    }

    /// Executes every branch from the same state, under its condition and the
    /// negation of the previous ones, then merges the variables, the return
    /// state and the value with `ite`. Without `otherwise`, the last case keeps
    /// the state unchanged and has no value.
    fn merge_branches(
        &mut self,
        arms: Vec<(String, &'a Block)>,
        otherwise: Option<&'a Block>,
    ) -> T<String> {
        let base = self.state.clone();
        let conds: Vec<String> = arms.iter().map(|(c, _)| c.clone()).collect();
        let mut outcomes: Vec<(State, Option<String>)> = Vec::new();
        for (i, (c, body)) in arms.iter().enumerate() {
            let pushed = i + 1;
            self.path
                .extend(conds[..i].iter().map(|c| format!("(not {c})")));
            self.path.push(c.clone());
            self.state = base.clone();
            let value = self.exec(body);
            self.path.truncate(self.path.len() - pushed);
            outcomes.push((std::mem::take(&mut self.state), value?));
        }
        self.path.extend(conds.iter().map(|c| format!("(not {c})")));
        self.state = base.clone();
        let value = match otherwise {
            Some(b) => self.exec(b),
            None => Ok(None),
        };
        self.path.truncate(self.path.len() - conds.len());
        let last = (std::mem::take(&mut self.state), value?);
        let all: Vec<&(State, Option<String>)> = outcomes.iter().chain([&last]).collect();

        let mut merged = base.clone();
        for id in base.vars.keys() {
            let terms: Vec<&String> = all.iter().map(|(s, _)| &s.vars[id]).collect();
            if terms.iter().all(|t| *t == terms[0]) {
                merged.vars.insert(id.clone(), terms[0].clone());
                continue;
            }
            let sort = self.sorts.get(terms[0]).cloned().unwrap_or(Sort::Int);
            let chain = ite_chain(&conds, &terms);
            let sym = self.define("l", sort, &chain);
            merged.vars.insert(id.clone(), sym);
        }
        let dones: Vec<String> = all
            .iter()
            .map(|(s, _)| s.done.clone().unwrap_or_else(|| "false".to_string()))
            .collect();
        if dones.iter().any(|d| d != "false") {
            merged.done = Some(ite_chain(&conds, &dones.iter().collect::<Vec<_>>()));
            let rets: Vec<String> = all
                .iter()
                .map(|(s, _)| s.ret.clone().unwrap_or_else(|| "0".to_string()))
                .collect();
            merged.ret = Some(ite_chain(&conds, &rets.iter().collect::<Vec<_>>()));
        }
        self.state = merged;
        let values: Option<Vec<String>> = all.iter().map(|(_, v)| v.clone()).collect();
        match values {
            Some(values) => Ok(ite_chain(&conds, &values.iter().collect::<Vec<_>>())),
            // A branch used as a statement has no value; any placeholder will do.
            None => Ok("0".to_string()),
        }
    }

    /// A call: a fresh result, assumed to satisfy the callee's contract; the
    /// callee's preconditions become obligations under the current guard.
    fn call(&mut self, e: &'a Expr, callee: &'a Expr, args: &'a [Arg]) -> T<String> {
        let def = self
            .env
            .def_at(self.m, callee.span)
            .cloned()
            .ok_or("call of a method or a value")?;
        if def.0 == "builtin::old" {
            if self
                .f
                .sig
                .params
                .iter()
                .any(|p| matches!(p, Param::Named { mutable: true, .. }))
            {
                return Err("`old` with `var` parameters".to_string());
            }
            return match args {
                [arg] => self.expr(&arg.value),
                _ => Err("`old` takes one argument".to_string()),
            };
        }
        if let Some(Item::Variant { .. }) = self.env.items.get(&def) {
            let (c, sort) = self.ctor_of(&def.0)?;
            let values: T<Vec<String>> = args.iter().map(|a| self.expr(&a.value)).collect();
            let term = apply(&c.name, &values?);
            self.construction_goal(&term, &sort, e.span)?;
            return Ok(term);
        }
        let Some(Item::Fn { module, sig }) = self.env.items.get(&def) else {
            return Err(format!("call of `{}`", self.src(callee.span)));
        };
        let (module, sig): (usize, &'a FnSig) = (*module, sig);
        if !sig.generics.is_empty() {
            return Err(format!("call of generic function `{}`", sig.name.name));
        }
        let named: Vec<(&'a Ident, &'a Type)> = sig
            .params
            .iter()
            .filter_map(|p| match p {
                Param::Named { name, ty, .. } => Some((name, ty)),
                _ => None,
            })
            .collect();
        let mut actual: HashMap<String, String> = HashMap::new();
        for (i, a) in args.iter().enumerate() {
            let name = match &a.label {
                Some(l) => l.name.clone(),
                None => named
                    .get(i)
                    .map(|(n, _)| n.name.clone())
                    .ok_or("too many arguments")?,
            };
            actual.insert(name, self.expr(&a.value)?);
        }
        let ret_ty = sig
            .ret
            .as_ref()
            .ok_or("call of a function returning `Unit`")?;
        let ret_sort = self.ty_sort(&self.env.lower(module, ret_ty))?;
        self.fresh += 1;
        let r = format!("r_{}", self.fresh);
        self.declare(&r, ret_sort.clone());

        // The callee's contract, written in terms of the actual arguments.
        let mut callee_vars = HashMap::new();
        for (name, _) in &named {
            let value = actual
                .get(&name.name)
                .cloned()
                .ok_or(format!("missing argument `{}`", name.name))?;
            callee_vars.insert(format!("local:{}", name.span.lo), value);
        }
        let saved_vars = std::mem::replace(&mut self.state.vars, callee_vars);
        let saved_m = std::mem::replace(&mut self.m, module);
        let saved_result = std::mem::replace(&mut self.result_sym, r.clone());
        let contract = self.callee_contract(module, sig, &named, &actual, ret_ty, &r);
        self.m = saved_m;
        self.state.vars = saved_vars;
        self.result_sym = saved_result;
        let (pre, post) = contract?;

        if !pre.is_empty() {
            let text = sig
                .requires
                .iter()
                .map(|r| self.src_in(module, r.span))
                .collect::<Vec<_>>()
                .join(" and ");
            let text = if text.is_empty() {
                "parameter refinements".to_string()
            } else {
                text
            };
            self.goal(
                &format!("precondition of {}", sig.name.name),
                text,
                e.span,
                &and(&pre),
            );
        }
        let mut post = post;
        post.extend(self.validity(&r, &ret_sort, 0)?);
        if !post.is_empty() {
            self.assumptions
                .push(format!("(=> {} {})", self.guard(), and(&post)));
        }
        Ok(r)
    }

    /// The callee's preconditions and postconditions, in terms of the actual
    /// arguments and of `r`, the call's result.
    fn callee_contract(
        &mut self,
        module: usize,
        sig: &'a FnSig,
        named: &[(&'a Ident, &'a Type)],
        actual: &HashMap<String, String>,
        ret_ty: &'a Type,
        r: &str,
    ) -> T<(Vec<String>, Vec<String>)> {
        let mut pre = Vec::new();
        for (name, ty) in named {
            pre.extend(self.constraints(module, ty, &actual[&name.name])?);
        }
        for r_expr in &sig.requires {
            pre.push(self.expr(r_expr)?);
        }
        let mut post = self.constraints(module, ret_ty, r)?;
        for e in &sig.ensures {
            post.push(self.expr(e)?);
        }
        Ok((pre, post))
    }
}

/// `ite(c1, t1, ite(c2, t2, ... default))`, with one more term than conditions.
/// `(f a b)`, or `f` alone without arguments.
fn apply(f: &str, args: &[String]) -> String {
    if args.is_empty() {
        f.to_string()
    } else {
        format!("({f} {})", args.join(" "))
    }
}

fn ite_chain(conds: &[String], terms: &[&String]) -> String {
    let mut out = terms[terms.len() - 1].clone();
    for (c, t) in conds.iter().zip(terms).rev() {
        out = format!("(ite {c} {t} {out})");
    }
    out
}

fn has_refinement(env: &Env, m: usize, t: &Type) -> bool {
    match &t.kind {
        TypeKind::Refined { .. } => true,
        TypeKind::Named { path, .. } => {
            let def = path.iter().rev().find_map(|i| env.def_at(m, i.span));
            match def.and_then(|d| env.items.get(d)) {
                Some(Item::Alias { module, decl }) => has_refinement(env, *module, &decl.ty),
                _ => false,
            }
        }
        _ => false,
    }
}

fn cmp(op: BinOp) -> &'static str {
    match op {
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::Ne => "distinct",
        _ => "=",
    }
}

/// Writ's `/` truncates towards zero; SMT-LIB's `div` does not.
fn tdiv(a: &str, b: &str) -> String {
    format!(
        "(ite (= (>= {a} 0) (>= {b} 0)) (div (abs {a}) (abs {b})) (- (div (abs {a}) (abs {b}))))"
    )
}

fn and(items: &[String]) -> String {
    match items {
        [] => "true".to_string(),
        [one] => one.clone(),
        many => format!("(and {})", many.join(" ")),
    }
}

fn script(
    base: &(Vec<String>, Vec<String>),
    decls: &[String],
    assumptions: &[String],
    goal: &str,
) -> String {
    let mut out = String::from("(set-option :produce-models true)\n(set-logic ALL)\n");
    for d in base.0.iter().chain(decls) {
        out.push_str(d);
        out.push('\n');
    }
    for a in base.1.iter().chain(assumptions) {
        out.push_str(&format!("(assert {a})\n"));
    }
    out.push_str(&format!(
        "(assert (not {goal}))\n(check-sat)\n(get-model)\n"
    ));
    out
}

/// The SMT solver to run: `$WRIT_SMT`, or `z3` on the `PATH`.
pub fn solver() -> Option<String> {
    if let Ok(path) = std::env::var("WRIT_SMT") {
        return Some(path);
    }
    let found = Command::new("z3")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    found.is_ok_and(|s| s.success()).then(|| "z3".to_string())
}

/// Solves every pending obligation with `solver` (a `z3`-compatible binary).
pub fn solve(obligations: &mut [Obligation], solver: &str) {
    solve_cached(obligations, solver, None);
}

/// Like `solve`, reusing results stored in `cache`. An obligation is keyed by
/// a hash of its whole SMT-LIB script, which covers the function, the
/// contracts of its callees and the types it uses: any relevant edit misses
/// the cache. Returns how many results came from the cache.
pub fn solve_cached(
    obligations: &mut [Obligation],
    solver: &str,
    cache: Option<&std::path::Path>,
) -> usize {
    let mut hits = 0;
    for o in obligations
        .iter_mut()
        .filter(|o| o.status == Status::Pending)
    {
        let entry = cache.map(|dir| dir.join(format!("{:016x}.json", cache_key(solver, &o.smt))));
        let cached = entry
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str::<Status>(&text).ok());
        if let Some(status) = cached {
            o.status = status;
            hits += 1;
            continue;
        }
        o.status = run(solver, &o.smt, &o.ctors);
        let keep = matches!(o.status, Status::Proved | Status::Failed { .. });
        if let (Some(path), true) = (entry, keep) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(
                &path,
                serde_json::to_string(&o.status).expect("a status serializes"),
            );
        }
    }
    hits
}

fn cache_key(solver: &str, smt: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    solver.hash(&mut h);
    smt.hash(&mut h);
    h.finish()
}

fn run(solver: &str, smt: &str, ctors: &[(String, String, Vec<String>)]) -> Status {
    let child = Command::new(solver)
        .args(["-in", "-T:10"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = child else {
        return Status::Unknown {
            reason: format!("cannot run `{solver}`"),
        };
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(smt.as_bytes());
    }
    let Ok(out) = child.wait_with_output() else {
        return Status::Unknown {
            reason: "the solver did not finish".to_string(),
        };
    };
    let text = String::from_utf8_lossy(&out.stdout);
    match text.lines().next().map(str::trim) {
        Some("unsat") => Status::Proved,
        Some("sat") => Status::Failed {
            counterexample: model(&text, ctors),
        },
        Some("unknown") => Status::Unknown {
            reason: "the solver gave up".to_string(),
        },
        _ => Status::Unknown {
            reason: format!("unexpected solver output: {}", text.trim()),
        },
    }
}

/// An S-expression from the solver's output.
enum Sexp {
    Atom(String),
    List(Vec<Sexp>),
}

fn parse_sexps(text: &str) -> Vec<Sexp> {
    let spaced = text.replace('(', " ( ").replace(')', " ) ");
    let mut stack: Vec<Vec<Sexp>> = vec![Vec::new()];
    for t in spaced.split_whitespace() {
        match t {
            "(" => stack.push(Vec::new()),
            ")" => {
                let list = stack.pop().unwrap_or_default();
                match stack.last_mut() {
                    Some(parent) => parent.push(Sexp::List(list)),
                    None => return Vec::new(),
                }
            }
            _ => {
                if let Some(top) = stack.last_mut() {
                    top.push(Sexp::Atom(t.to_string()));
                }
            }
        }
    }
    stack.pop().unwrap_or_default()
}

/// A model value as Writ source: `-3`, `Account { balance: 0, limit: 1 }`, `Circle(2)`.
fn show_value(v: &Sexp, ctors: &[(String, String, Vec<String>)]) -> String {
    let ctor = |name: &str| ctors.iter().find(|(smt, _, _)| smt == name);
    match v {
        Sexp::Atom(a) => ctor(a).map_or_else(|| a.clone(), |(_, writ, _)| writ.clone()),
        Sexp::List(items) => match items.as_slice() {
            [Sexp::Atom(minus), x] if minus == "-" => format!("-{}", show_value(x, ctors)),
            [Sexp::Atom(head), args @ ..] => match ctor(head) {
                Some((_, writ, fields)) if fields.len() == 1 && fields[0] == "0" => {
                    format!("{writ}({})", show_value(&args[0], ctors))
                }
                Some((_, writ, fields)) => {
                    let parts: Vec<String> = fields
                        .iter()
                        .zip(args)
                        .map(|(f, a)| format!("{f}: {}", show_value(a, ctors)))
                        .collect();
                    format!("{writ} {{ {} }}", parts.join(", "))
                }
                None => format!("({head} ...)"),
            },
            _ => "?".to_string(),
        },
    }
}

/// Parameter values from a model: `(define-fun v_a () Int (- 3))` gives `a = -3`.
fn model(text: &str, ctors: &[(String, String, Vec<String>)]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for top in parse_sexps(text) {
        let Sexp::List(defs) = top else {
            continue;
        };
        for def in &defs {
            let Sexp::List(parts) = def else {
                continue;
            };
            if let [Sexp::Atom(kw), Sexp::Atom(name), _, _, value] = parts.as_slice()
                && kw == "define-fun"
                && let Some(param) = name.strip_prefix("v_")
            {
                out.push((param.to_string(), show_value(value, ctors)));
            }
        }
    }
    out.sort();
    out
}
