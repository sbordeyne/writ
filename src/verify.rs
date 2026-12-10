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
//! known. Calls are verified modularly: the callee's preconditions become
//! obligations, and its postconditions are assumed where they hold. A call
//! that changes nothing is an uninterpreted function of its arguments.
//!
//! Values are `Int`, `Bool` (aliases included), records and enums (generic
//! ones are declared once per instantiation, `Option<Int>` as `D_Option_Int`)
//! and lists (SMT sequences); interfaces and extern types are uninterpreted
//! sorts. The expression types come from the type checker.
//! Supported: `let`, `var`, `var` parameters, assignment (fields included),
//! `if`, `match`, `while`, `for` over a range or a list, `return` (inside loops
//! too), `assert`, arithmetic, comparisons, logic, constants, calls, methods
//! (`List`, `Option` and `Result` methods have built-in meanings; the others
//! are modular), and the `sorted` and `nonempty` predicates.

use crate::ast::*;
use crate::resolve::DefId;
use crate::span::Span;
use crate::types::env::{Env, Item};
use crate::types::ty;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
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
    /// A `String`.
    Str,
    /// A `Float`: an IEEE 754 double, as at runtime.
    Float,
    /// A `List`.
    Seq(Box<Sort>),
    /// An interface or extern type, or a generic parameter: values are only
    /// compared and passed to methods, as an uninterpreted sort of this name.
    Opaque(String),
    /// A function value: an SMT array from its parameters to its result.
    Fun(Vec<Sort>, Box<Sort>),
}

impl Sort {
    fn smt(&self) -> String {
        match self {
            Sort::Int => "Int".to_string(),
            Sort::Bool => "Bool".to_string(),
            Sort::Data(name) => name.clone(),
            Sort::Str => "String".to_string(),
            Sort::Float => "Float64".to_string(),
            Sort::Seq(elem) => format!("(Seq {})", elem.smt()),
            Sort::Opaque(name) => name.clone(),
            Sort::Fun(params, ret) => {
                let params: Vec<String> = params.iter().map(Sort::smt).collect();
                format!("(Array {} {})", params.join(" "), ret.smt())
            }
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
    /// For each field declared as a bare type parameter, its position.
    params: Vec<Option<usize>>,
}

#[derive(Clone, Debug)]
struct Datatype {
    name: String,
    /// The DefId of the record or enum.
    def: String,
    ctors: Vec<Ctor>,
}

type T<X> = Result<X, String>;

/// The id of `self` among the variables of a method body.
const SELF: &str = "self";
const CAPABILITY: &str = "std.prelude::Capability";
const PRED_SORTED: &str = "std.prelude::sorted";
const PRED_NONEMPTY: &str = "std.prelude::nonempty";

/// Builds the obligations of every function of `module`.
pub(crate) fn obligations(env: &Env, module: usize) -> Vec<Obligation> {
    let mut out = Vec::new();
    for decl in &env.modules[module].ast.decls {
        match &decl.kind {
            DeclKind::Fn(f) => out.extend(Body::new(env, module, f, None).obligations()),
            DeclKind::Impl(imp) => {
                let self_ty = env.lower(module, &imp.target);
                for method in imp.methods.iter().filter(|m| !m.external) {
                    let mut body = Body::new(env, module, &method.decl, Some(self_ty.clone()));
                    body.own_params
                        .extend(env.generic_ids(module, &imp.generics));
                    out.extend(body.obligations());
                }
            }
            _ => {}
        }
    }
    out
}

/// The symbolic state at a point of the body.
#[derive(Clone, Default)]
struct State {
    /// SMT term of each local binding id (`local:<offset>`). Ordered, so
    /// that the scripts, and the cache keys, are the same on every run.
    vars: BTreeMap<String, String>,
    /// True once the body has returned on the current path; `None` is false.
    done: Option<String>,
    /// The value returned, when `done`.
    ret: Option<String>,
    /// True once the current loop iteration was left by `break` or `continue`.
    jump: Option<String>,
    /// True once the current loop iteration was left by `break`.
    broke: Option<String>,
}

/// An obligation found inside the body: (kind, text, span, goal, and how
/// many of the body's assumptions precede it). A goal may only use the facts
/// established before it: later ones (after a loop, after an `assert`) are
/// justified by obligations of their own, and would make it prove itself.
type Goal = (String, String, Span, String, usize);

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
    /// Datatypes declared so far, by `type_key` of their instantiation.
    datatypes: HashMap<String, Datatype>,
    /// Datatypes being declared, to detect recursive types.
    declaring: Vec<String>,
    /// What `self` stands for in a record invariant or a callee's contract;
    /// in a method body, `self` is the variable `SELF` instead.
    self_term: Option<(String, Sort)>,
    /// The type of `self` when the function is a method.
    self_ty: Option<ty::Ty>,
    /// The variables as they were on entry, for `old(e)`.
    old_vars: Option<BTreeMap<String, String>>,
    /// How many loops enclose the current point.
    loops: usize,
    /// Generic parameters of the function itself, verified for any type as
    /// uninterpreted sorts.
    own_params: HashSet<String>,
    /// The types a generic callee is instantiated with, while its contract
    /// is translated.
    subst: HashMap<String, ty::Ty>,
    /// What `self` stood for on entry, for `old(e)`.
    old_self: Option<(String, Sort)>,
    /// The function's `decreases` measure on entry, for its recursive calls.
    entry_measure: Option<String>,
    /// Uninterpreted sorts declared so far: SMT name to DefId.
    opaques: HashMap<String, String>,
    /// Uninterpreted functions declared so far.
    functions: HashSet<String>,
}

impl<'e, 'a> Body<'e, 'a> {
    fn new(env: &'e Env<'a>, m: usize, f: &'a FnDecl, self_ty: Option<ty::Ty>) -> Self {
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
            self_ty,
            old_vars: None,
            loops: 0,
            own_params: HashSet::new(),
            subst: HashMap::new(),
            old_self: None,
            entry_measure: None,
            opaques: HashMap::new(),
            functions: HashSet::new(),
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
        // Contracts are read after the body, on every path. What their calls
        // add (declarations, guarded postconditions) is shared by every script.
        self.state.done = None;
        let mut translated = Vec::new();
        for (kind, text, span) in contracts {
            let goal = if kind == "ensures" {
                let e = sig
                    .ensures
                    .iter()
                    .find(|e| e.span == span)
                    .expect("an ensures clause");
                self.expr(e)
            } else {
                let ret = sig.ret.as_ref().expect("a return type");
                self.constraints(self.m, ret, "result").map(|c| and(&c))
            };
            translated.push((kind, text, span, goal));
        }
        let base = (self.decls.clone(), self.assumptions.clone());
        let mut out = Vec::new();
        for (kind, text, span, goal) in translated {
            let (smt, status) = match goal {
                Ok(goal) => (script(&base.0, &base.1, &goal), Status::Pending),
                Err(reason) => (String::new(), Status::Unsupported { reason }),
            };
            out.push(self.obligation(kind, text, span, smt, status));
        }
        for (kind, text, span, goal, known) in &self.goals {
            let smt = script(&base.0, &base.1[..*known], goal);
            out.push(self.obligation(kind, text.clone(), *span, smt, Status::Pending));
        }
        out
    }

    /// Declares the parameters, assumes their refinements and `requires`, and
    /// defines `result` by executing the body.
    fn build(&mut self) -> T<()> {
        let sig = &self.f.sig;
        let generics = self.env.generic_ids(self.m, &sig.generics);
        self.own_params.extend(generics);
        for p in &sig.params {
            let (name, ty) = match p {
                Param::Named { name, ty, .. } => (name, ty),
                Param::SelfParam(_) | Param::VarSelf(_) => {
                    // The method's own `self` is a variable like any other.
                    let t = self.self_ty.clone().ok_or("`self`")?;
                    let sort = self.ty_sort(&t)?;
                    self.declare("v_self", sort.clone());
                    let facts = self.validity("v_self", &sort, 0)?;
                    self.assumptions.extend(facts);
                    self.state
                        .vars
                        .insert(SELF.to_string(), "v_self".to_string());
                    continue;
                }
            };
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
        self.old_vars = Some(self.state.vars.clone());
        for r in &sig.requires {
            let c = self.expr(r)?;
            self.assumptions.push(c);
        }
        if let Some(d) = &sig.decreases {
            let m = self.expr(d)?;
            let m = self.define("l", Sort::Int, &m);
            self.goal(
                "measure not negative",
                self.src(d.span),
                d.span,
                &format!("(>= {m} 0)"),
            );
            self.entry_measure = Some(m);
        }
        let value = self.exec(&self.f.body)?;
        let Some(ret) = sig
            .ret
            .as_ref()
            .filter(|t| !self.env.lower(self.m, t).is(ty::UNIT))
        else {
            return Ok(());
        };
        let ret_sort = self.sort_of(ret)?;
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

    /// The type the type checker found for the expression at `span`, when it
    /// is fully known (not a generic parameter of a callee).
    fn ty_at(&self, span: Span) -> Option<ty::Ty> {
        self.raw_ty(span).filter(|t| self.concrete(t))
    }

    /// The type at `span`, with the current instantiation applied.
    fn raw_ty(&self, span: Span) -> Option<ty::Ty> {
        let t = self.env.modules[self.m].types.get(&span)?;
        Some(t.subst(&self.subst))
    }

    /// True when every part of `t` is known: generic parameters only of the
    /// function being verified, no inference variable or error.
    fn concrete(&self, t: &ty::Ty) -> bool {
        match t {
            ty::Ty::Named(_, args) => args.iter().all(|a| self.concrete(a)),
            ty::Ty::Fn(params, ret) => {
                params.iter().all(|p| self.concrete(p)) && self.concrete(ret)
            }
            ty::Ty::Param(id, _) => self.own_params.contains(id),
            _ => false,
        }
    }

    fn ty_sort(&mut self, t: &ty::Ty) -> T<Sort> {
        let t = &t.subst(&self.subst);
        match t {
            t if t.is(ty::INT) => Ok(Sort::Int),
            t if t.is(ty::BOOL) => Ok(Sort::Bool),
            t if t.is(ty::STRING) => Ok(Sort::Str),
            t if t.is(ty::FLOAT) => Ok(Sort::Float),
            ty::Ty::Named(def, args) if def.0 == ty::LIST && args.len() == 1 => {
                Ok(Sort::Seq(Box::new(self.ty_sort(&args[0])?)))
            }
            ty::Ty::Named(def, args) => match self.env.items.get(def) {
                Some(Item::Record { .. } | Item::Enum { .. }) => {
                    self.datatype(&def.0, args).map(Sort::Data)
                }
                Some(Item::Interface { .. } | Item::Extern { .. })
                    if args.is_empty() && self.opaque_allowed(def) =>
                {
                    Ok(Sort::Opaque(self.opaque(&def.0)))
                }
                _ => Err(format!("type `{t}`")),
            },
            ty::Ty::Param(id, name) if self.own_params.contains(id) => {
                let sort = format!("P_{name}");
                if !self.opaques.contains_key(&sort) {
                    self.decls.push(format!("(declare-sort {sort} 0)"));
                    self.opaques.insert(sort.clone(), String::new());
                }
                Ok(Sort::Opaque(sort))
            }
            ty::Ty::Param(_, name) => Err(format!("generic type `{name}`")),
            ty::Ty::Fn(params, ret) if !params.is_empty() => {
                let params: T<Vec<Sort>> = params.iter().map(|p| self.ty_sort(p)).collect();
                Ok(Sort::Fun(params?, Box::new(self.ty_sort(ret)?)))
            }
            other => Err(format!("type `{other}`")),
        }
    }

    /// Values of an interface or extern type can be opaque, except text and
    /// floats, which have operators. Capabilities are opaque too, but a call
    /// that involves one is not a function of its inputs (see `invoke`).
    fn opaque_allowed(&self, def: &DefId) -> bool {
        ![ty::STRING, ty::FLOAT].contains(&def.0.as_str())
    }

    fn is_capability(&self, sort: &Sort) -> bool {
        let capability = DefId(CAPABILITY.to_string());
        match sort {
            Sort::Opaque(name) => self
                .opaques
                .get(name)
                .is_some_and(|def| self.env.implements(&DefId(def.clone()), &capability)),
            _ => false,
        }
    }

    /// The uninterpreted sort of an interface or extern type.
    fn opaque(&mut self, def: &str) -> String {
        let short: String = ty::short_name(&DefId(def.to_string()))
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let name = format!("I_{short}");
        if !self.opaques.contains_key(&name) {
            self.decls.push(format!("(declare-sort {name} 0)"));
            self.opaques.insert(name.clone(), def.to_string());
        }
        name
    }

    /// Declares the datatype of a record or enum instantiated with `args` (and
    /// the datatypes of its fields first).
    fn datatype(&mut self, def: &str, args: &[ty::Ty]) -> T<String> {
        let key = type_key(def, args);
        if let Some(d) = self.datatypes.get(&key) {
            return Ok(d.name.clone());
        }
        let id = DefId(def.to_string());
        if self.declaring.contains(&key) {
            return Err(format!("recursive type `{}`", ty::short_name(&id)));
        }
        let mut short = ty::short_name(&id);
        for a in args {
            short.push('_');
            short.push_str(&a.to_string());
        }
        let short: String = short
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        self.declaring.push(key.clone());
        let name = format!("D_{short}");
        let ctors = self.ctors(&id, args, &name);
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
            key,
            Datatype {
                name: name.clone(),
                def: def.to_string(),
                ctors,
            },
        );
        Ok(name)
    }

    /// The sort of a field declared as `t` in `module`, inside an owner whose
    /// generic parameters are mapped by `map`, and the parameter's position
    /// when the field is declared as a bare parameter.
    fn field_sort(
        &mut self,
        module: usize,
        t: &Type,
        params: &[ty::Ty],
        map: &HashMap<String, ty::Ty>,
    ) -> T<(Sort, Option<usize>)> {
        let declared = self.env.lower(module, t);
        let position = params.iter().position(|p| *p == declared);
        Ok((self.ty_sort(&declared.subst(map))?, position))
    }

    fn ctors(&mut self, id: &DefId, args: &[ty::Ty], name: &str) -> T<Vec<Ctor>> {
        let params = self.env.type_params(id);
        let map = self.env.subst_for(id, args);
        match self.env.items.get(id) {
            Some(Item::Record { module, decl }) => {
                let mut fields = Vec::new();
                let mut positions = Vec::new();
                for f in &decl.fields {
                    let (sort, position) = self.field_sort(*module, &f.ty, &params, &map)?;
                    fields.push((
                        f.name.name.clone(),
                        format!("{name}__{}", f.name.name),
                        sort,
                    ));
                    positions.push(position);
                }
                Ok(vec![Ctor {
                    def: id.0.clone(),
                    name: format!("{name}__mk"),
                    fields,
                    params: positions,
                }])
            }
            Some(Item::Enum { module, decl }) => {
                let mut out = Vec::new();
                for v in &decl.variants {
                    let ctor = format!("{name}__{}", v.name.name);
                    let mut fields = Vec::new();
                    let mut positions = Vec::new();
                    let declared: Vec<(String, &Type)> = match &v.payload {
                        VariantPayload::Unit => Vec::new(),
                        VariantPayload::Positional(t) => vec![("0".to_string(), t)],
                        VariantPayload::Fields(fs) => {
                            fs.iter().map(|f| (f.name.name.clone(), &f.ty)).collect()
                        }
                    };
                    for (field, t) in declared {
                        let (sort, position) = self.field_sort(*module, t, &params, &map)?;
                        fields.push((field.clone(), format!("{ctor}__{field}"), sort));
                        positions.push(position);
                    }
                    out.push(Ctor {
                        def: format!("{}::{}", id.0, v.name.name),
                        name: ctor,
                        fields,
                        params: positions,
                    });
                }
                Ok(out)
            }
            _ => Err("type".to_string()),
        }
    }

    /// The constructor `def` (a record or variant) of the value at `span`,
    /// and its datatype's sort.
    fn ctor_at(&mut self, def: &str, span: Span) -> T<(Ctor, Sort)> {
        let sort = match self.ty_at(span) {
            Some(t) => self.ty_sort(&t)?,
            None => {
                let owner = match self.env.items.get(&DefId(def.to_string())) {
                    Some(Item::Variant { enum_id, .. }) => enum_id.0.clone(),
                    Some(Item::Record { .. }) => def.to_string(),
                    _ => return Err("constructor".to_string()),
                };
                Sort::Data(self.datatype(&owner, &[])?)
            }
        };
        self.ctor_in(def, &sort)
    }

    /// The constructor `def` of the datatype `sort`.
    fn ctor_in(&self, def: &str, sort: &Sort) -> T<(Ctor, Sort)> {
        let ctor = self
            .datatype_by_sort(sort)
            .and_then(|d| d.ctors.into_iter().find(|c| c.def == def))
            .ok_or("constructor")?;
        Ok((ctor, sort.clone()))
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
        if depth > 3 {
            return Ok(Vec::new());
        }
        if let Sort::Seq(elem) = sort {
            let q = self.bound();
            let inner = self.validity(&format!("(seq.nth {term} {q})"), elem, depth + 1)?;
            if inner.is_empty() {
                return Ok(Vec::new());
            }
            return Ok(vec![forall_index(&q, term, &and(&inner))]);
        }
        let Some(dt) = self.datatype_by_sort(sort) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for ctor in &dt.ctors {
            let id = DefId(ctor.def.clone());
            let (module, declared, invariants): (usize, Vec<&'a FieldDecl>, Vec<&'a Expr>) =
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
                        _ => (*module, Vec::new(), Vec::new()),
                    },
                    _ => continue,
                };
            let mut facts = Vec::new();
            for (field, sel, fsort) in &ctor.fields {
                let sub = format!("({sel} {term})");
                if let Some(f) = declared.iter().find(|f| f.name.name == *field) {
                    facts.extend(self.constraints(module, &f.ty, &sub)?);
                }
                facts.extend(self.validity(&sub, fsort, depth + 1)?);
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

    /// A fresh name for a quantified variable.
    fn bound(&mut self) -> String {
        self.fresh += 1;
        format!("q_{}", self.fresh)
    }

    /// The condition under which the current point is reached.
    fn guard(&self) -> String {
        let mut parts = self.path.clone();
        for flag in [&self.state.done, &self.state.jump].into_iter().flatten() {
            parts.push(format!("(not {flag})"));
        }
        and(&parts)
    }

    fn goal(&mut self, kind: &str, text: String, span: Span, fact: &str) {
        let goal = format!("(=> {} {fact})", self.guard());
        let known = self.assumptions.len();
        self.goals.push((kind.to_string(), text, span, goal, known));
    }

    // ------------------------------------------------------------ refinements

    /// The refinements on `t` (through aliases, and inside type arguments:
    /// `Option<Int where >= 0>`), as SMT facts about `subject`.
    fn constraints(&mut self, m: usize, t: &'a Type, subject: &str) -> T<Vec<String>> {
        match &t.kind {
            TypeKind::Refined { base, refinement } => {
                let mut out = self.constraints(m, base, subject)?;
                out.push(self.refinement(m, refinement, subject)?);
                Ok(out)
            }
            TypeKind::Named { path, args } => {
                let def = path
                    .iter()
                    .rev()
                    .find_map(|i| self.env.def_at(m, i.span))
                    .cloned();
                match def.as_ref().and_then(|d| self.env.items.get(d)) {
                    Some(Item::Alias { module, decl }) => {
                        self.constraints(*module, &decl.ty, subject)
                    }
                    _ if args.iter().any(|a| has_refinement(self.env, m, a)) => {
                        self.argument_constraints(m, t, args, subject)
                    }
                    _ => Ok(Vec::new()),
                }
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Refinements of the type arguments: on every item of a list, and on the
    /// fields of a record or variant declared as the refined parameter.
    fn argument_constraints(
        &mut self,
        m: usize,
        t: &'a Type,
        args: &'a [Type],
        subject: &str,
    ) -> T<Vec<String>> {
        let sort = self.ty_sort(&self.env.lower(m, t))?;
        if let Sort::Seq(_) = sort {
            let q = self.bound();
            let inner = self.constraints(m, &args[0], &format!("(seq.nth {subject} {q})"))?;
            return Ok(match inner.is_empty() {
                true => Vec::new(),
                false => vec![forall_index(&q, subject, &and(&inner))],
            });
        }
        let dt = self
            .datatype_by_sort(&sort)
            .ok_or("refined type argument")?;
        let mut out = Vec::new();
        for ctor in &dt.ctors {
            let mut facts = Vec::new();
            for ((_, sel, _), position) in ctor.fields.iter().zip(&ctor.params) {
                if let Some(arg) = position.and_then(|i| args.get(i)) {
                    facts.extend(self.constraints(m, arg, &format!("({sel} {subject})"))?);
                }
            }
            match (facts.is_empty(), dt.ctors.len()) {
                (true, _) => {}
                (false, 1) => out.extend(facts),
                _ => out.push(format!(
                    "(=> ((_ is {}) {subject}) {})",
                    ctor.name,
                    and(&facts)
                )),
            }
        }
        Ok(out)
    }

    /// `sorted` and `nonempty` applied to `subject`, as SMT facts.
    fn predicate(&mut self, def: &str, subject: &str) -> Option<String> {
        match def {
            PRED_SORTED => {
                let (i, j) = (self.bound(), self.bound());
                Some(format!(
                    "(forall (({i} Int) ({j} Int)) (=> (and (<= 0 {i}) (< {i} {j}) (< {j} (seq.len {subject}))) (<= (seq.nth {subject} {i}) (seq.nth {subject} {j}))))"
                ))
            }
            PRED_NONEMPTY => Some(format!("(> (seq.len {subject}) 0)")),
            _ => None,
        }
    }

    fn refinement(&mut self, m: usize, r: &'a Refinement, subject: &str) -> T<String> {
        let saved = self.m;
        self.m = m;
        let out = match &r.kind {
            RefinementKind::Compare { op, value } => match self.expr(value) {
                Ok(v) if self.sort_of_expr(value)? == Sort::Float => Ok(float_op(*op, subject, &v)),
                Ok(v) => Ok(format!("({} {subject} {v})", cmp(*op))),
                Err(e) => Err(e),
            },
            RefinementKind::Range { lo, hi } => match (self.expr(lo), self.expr(hi)) {
                (Ok(l), Ok(h)) if self.sort_of_expr(lo)? == Sort::Float => Ok(format!(
                    "(and {} {})",
                    float_op(BinOp::Ge, subject, &l),
                    float_op(BinOp::Lt, subject, &h)
                )),
                (Ok(lo), Ok(hi)) => Ok(format!("(and (>= {subject} {lo}) (< {subject} {hi}))")),
                (Err(e), _) | (_, Err(e)) => Err(e),
            },
            RefinementKind::Predicate { name, .. } => {
                let def = self.env.def_at(m, name.span).map(|d| d.0.clone());
                def.and_then(|d| self.predicate(&d, subject))
                    .ok_or(format!("predicate `{}`", name.name))
            }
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
            // After a `break` or `continue`, the rest of the iteration changes nothing.
            let jumped = self
                .state
                .jump
                .clone()
                .map(|j| (j, self.state.vars.clone()));
            value = self.stmt(s, last)?;
            if let Some((j, before)) = jumped {
                self.keep_if(&j, &before);
            }
        }
        Ok(value)
    }

    /// Where `cond` holds, the variables keep their values in `before`.
    fn keep_if(&mut self, cond: &str, before: &BTreeMap<String, String>) {
        for (id, old) in before {
            let Some(new) = self.state.vars.get(id).cloned() else {
                continue;
            };
            if new != *old {
                let sort = self.sorts.get(&new).cloned().unwrap_or(Sort::Int);
                let kept = self.define("l", sort, &format!("(ite {cond} {old} {new})"));
                self.state.vars.insert(id.clone(), kept);
            }
        }
    }

    /// Executes one statement; returns its value when it is the last
    /// expression of its block.
    fn stmt(&mut self, s: &'a Stmt, last: bool) -> T<Option<String>> {
        let mut value = None;
        {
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
                    let term = self.expr(v)?;
                    self.assign(target, term)?;
                }
                StmtKind::Return(e) => {
                    let v = match (e, &self.f.sig.ret) {
                        (Some(e), _) => self.expr(e)?,
                        // A `Unit` function returns nothing anyone reads.
                        (None, None) => "0".to_string(),
                        (None, Some(_)) => return Err("`return` without a value".to_string()),
                    };
                    self.return_value(&v, None);
                }
                StmtKind::While {
                    cond,
                    invariants,
                    decreases,
                    body,
                } => self.while_loop(cond, invariants, decreases.as_ref(), body)?,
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
                    if self.loops == 0 {
                        return Err("`break` or `continue` outside a loop".to_string());
                    }
                    let g = self.guard();
                    let or = |flag: &Option<String>| match flag {
                        Some(f) => format!("(or {f} {g})"),
                        None => g.clone(),
                    };
                    if matches!(s.kind, StmtKind::Break) {
                        self.state.broke = Some(or(&self.state.broke));
                    }
                    self.state.jump = Some(or(&self.state.jump));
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

    /// `fn(x) do let y = e ... end fn`: an SMT lambda. Its `let`s are inlined.
    /// Facts from calls inside it hold for every argument (`forall`), and so
    /// must the callees' preconditions, since it may be called with any. A
    /// call that needs a fresh result (through a capability, or changing a
    /// `var`) cannot be expressed inside a lambda.
    fn lambda(&mut self, e: &'a Expr, params: &'a [LambdaParam], body: &'a Block) -> T<String> {
        let Some(ty::Ty::Fn(types, _)) = self.ty_at(e.span) else {
            return Err("function value".to_string());
        };
        let [
            init @ ..,
            Stmt {
                kind: StmtKind::Expr(value),
                ..
            },
        ] = body.stmts.as_slice()
        else {
            return Err("function value that does not end with an expression".to_string());
        };
        let saved = self.state.vars.clone();
        let (mut bound, mut names) = (Vec::new(), Vec::new());
        for (p, t) in params.iter().zip(&types) {
            let sort = self.ty_sort(t)?;
            self.fresh += 1;
            let x = format!("x_{}", self.fresh);
            self.state
                .vars
                .insert(format!("local:{}", p.name.span.lo), x.clone());
            self.sorts.insert(x.clone(), sort.clone());
            bound.push(format!("({x} {})", sort.smt()));
            names.push(x);
        }
        let before = (self.decls.len(), self.assumptions.len(), self.goals.len());
        let term = self.lambda_body(init, value);
        self.state.vars = saved;
        let fresh = self.decls[before.0..]
            .iter()
            .any(|d| d.starts_with("(define-fun") || d.starts_with("(declare-const"));
        if fresh {
            return Err("function value whose body needs a fresh value (a capability call, a `match` binding)".to_string());
        }
        let quantified = |fact: &str| match names.iter().any(|x| mentions(fact, x)) {
            true => format!("(forall ({}) {fact})", bound.join(" ")),
            false => fact.to_string(),
        };
        for a in &mut self.assumptions[before.1..] {
            *a = quantified(a);
        }
        for g in &mut self.goals[before.2..] {
            g.3 = quantified(&g.3);
        }
        Ok(format!("(lambda ({}) {})", bound.join(" "), term?))
    }

    fn lambda_body(&mut self, init: &'a [Stmt], value: &'a Expr) -> T<String> {
        for s in init {
            match &s.kind {
                StmtKind::Let { name, value, .. } => {
                    let term = self.expr(value)?;
                    self.state
                        .vars
                        .insert(format!("local:{}", name.span.lo), term);
                }
                StmtKind::Note(_) => {}
                _ => return Err("function value with statements other than `let`".to_string()),
            }
        }
        self.expr(value)
    }

    /// Returns `v` from the function, on the current path and, if given,
    /// only when `when` holds.
    fn return_value(&mut self, v: &str, when: Option<&str>) {
        let mut g = self.guard();
        if let Some(c) = when {
            g = and(&[g, c.to_string()]);
        }
        let previous = self.state.ret.clone().unwrap_or_else(|| v.to_string());
        self.state.ret = Some(format!("(ite {g} {v} {previous})"));
        self.state.done = Some(match &self.state.done {
            Some(done) => format!("(or {done} {g})"),
            None => g,
        });
    }

    /// `e?`: the payload of `Ok` or `Some`; otherwise the function returns the
    /// `Err` (rebuilt in its own result type) or `None`.
    fn try_expr(&mut self, inner: &'a Expr) -> T<String> {
        let t = self.expr(inner)?;
        let sort = self.sort_of_expr(inner)?;
        let dt = self.datatype_by_sort(&sort).ok_or("`?`")?;
        let (ok, err) = match dt.def.as_str() {
            ty::RESULT => ("Ok", "Err"),
            ty::OPTION => ("Some", "None"),
            _ => return Err("`?` on something other than `Result` or `Option`".to_string()),
        };
        let (ok_ctor, _) = self.ctor_in(&format!("{}::{ok}", dt.def), &sort)?;
        let (err_ctor, _) = self.ctor_in(&format!("{}::{err}", dt.def), &sort)?;
        let ret = self
            .f
            .sig
            .ret
            .as_ref()
            .ok_or("`?` in a function returning `Unit`")?;
        let ret_sort = self.sort_of(ret)?;
        let (out_ctor, _) = self.ctor_in(&format!("{}::{err}", dt.def), &ret_sort)?;
        let payload: Vec<String> = err_ctor
            .fields
            .iter()
            .map(|(_, sel, _)| format!("({sel} {t})"))
            .collect();
        let failed = format!("((_ is {}) {t})", err_ctor.name);
        self.return_value(&apply(&out_ctor.name, &payload), Some(&failed));
        let (_, sel, _) = ok_ctor.fields.first().ok_or("`?`")?;
        Ok(format!("({sel} {t})"))
    }

    /// Gives `target` (a variable, or a field reached through one) the value
    /// `term`. Changing a field rebuilds the record, which must stay valid.
    fn assign(&mut self, target: &'a Expr, term: String) -> T<()> {
        match &target.kind {
            ExprKind::Name(_) => {
                let id = self
                    .env
                    .def_at(self.m, target.span)
                    .ok_or("unresolved name")?
                    .0
                    .clone();
                let sort = self.sort_of_expr(target)?;
                let sym = self.define("l", sort, &term);
                self.state.vars.insert(id, sym);
                Ok(())
            }
            ExprKind::Field { base, name } => {
                let b = self.expr(base)?;
                let sort = self.sort_of_expr(base)?;
                let dt = self
                    .datatype_by_sort(&sort)
                    .filter(|d| d.ctors.len() == 1)
                    .ok_or("assignment to a field of a non-record")?;
                let c = &dt.ctors[0];
                let values: Vec<String> = c
                    .fields
                    .iter()
                    .map(|(f, sel, _)| match *f == name.name {
                        true => term.clone(),
                        false => format!("({sel} {b})"),
                    })
                    .collect();
                let rebuilt = apply(&c.name, &values);
                self.construction_goal(&rebuilt, &sort, target.span)?;
                self.assign(base, rebuilt)
            }
            ExprKind::SelfRef if self.self_term.is_none() => {
                let sort = self.sort_of_expr(target)?;
                let sym = self.define("l", sort, &term);
                self.state.vars.insert(SELF.to_string(), sym);
                Ok(())
            }
            _ => Err(format!("assignment to `{}`", self.src(target.span))),
        }
    }

    /// Ids of the variables one run of `body` changes: it is executed once
    /// from the current state, and everything it adds is dropped again.
    fn modified_by(&mut self, body: &'a Block, bind: &dyn Fn(&mut Self)) -> T<Vec<String>> {
        let state = self.state.clone();
        let (decls, assumptions, goals, path) = (
            self.decls.len(),
            self.assumptions.len(),
            self.goals.len(),
            self.path.len(),
        );
        bind(self);
        self.state.jump = None;
        self.state.broke = None;
        self.loops += 1;
        let run = self.exec(body);
        self.loops -= 1;
        let after = std::mem::replace(&mut self.state, state);
        // Sorts, datatypes and functions stay declared: they are recorded as such.
        let kept: Vec<String> = self
            .decls
            .split_off(decls)
            .into_iter()
            .filter(|d| {
                ["(declare-datatypes", "(declare-sort", "(declare-fun"]
                    .iter()
                    .any(|p| d.starts_with(p))
            })
            .collect();
        self.decls.extend(kept);
        self.assumptions.truncate(assumptions);
        self.goals.truncate(goals);
        self.path.truncate(path);
        run?;
        Ok(self
            .state
            .vars
            .iter()
            .filter(|(id, term)| after.vars.get(*id) != Some(*term))
            .map(|(id, _)| id.clone())
            .collect())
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

    /// The function's postconditions (result refinement, then `ensures`) for
    /// the result `value`: (kind, text, span, fact). The preconditions of the
    /// calls inside them come too, as facts that hold wherever they are read.
    fn post_of(&mut self, value: &str) -> T<Vec<Goal>> {
        let sig = &self.f.sig;
        let goals = self.goals.len();
        let saved_path = std::mem::take(&mut self.path);
        let saved_done = self.state.done.take();
        let saved = std::mem::replace(&mut self.result_sym, value.to_string());
        let mut out = Vec::new();
        let mut run = || -> T<()> {
            if let Some(ret) = sig
                .ret
                .as_ref()
                .filter(|r| has_refinement(self.env, self.m, r))
            {
                let facts = self.constraints(self.m, ret, value)?;
                out.push((
                    "result refinement",
                    self.src(ret.span),
                    ret.span,
                    and(&facts),
                ));
            }
            for e in &sig.ensures {
                let fact = self.expr(e)?;
                out.push(("ensures", self.src(e.span), e.span, fact));
            }
            Ok(())
        };
        let r = run();
        self.result_sym = saved;
        self.state.done = saved_done;
        self.path = saved_path;
        let inner = self.goals.split_off(goals);
        r?;
        let mut post: Vec<Goal> = out
            .into_iter()
            .map(|(k, text, span, fact)| (k.to_string(), text, span, fact, 0))
            .collect();
        post.extend(inner);
        Ok(post)
    }

    /// A loop, cut at its invariants. `counter` is the hidden counter of a
    /// `for`, incremented after each iteration; `bind` binds the loop variable.
    /// A `return` inside the loop must establish the postconditions where it
    /// happens; after the loop they are assumed for the value returned.
    fn loop_at(
        &mut self,
        cond: &dyn Fn(&mut Self) -> T<String>,
        implicit: &dyn Fn(&mut Self) -> T<Vec<String>>,
        clauses: LoopClauses<'a>,
        body: &'a Block,
        counter: Option<String>,
        bind: &dyn Fn(&mut Self),
    ) -> T<()> {
        let invariants = clauses.invariants;
        // In an invariant, a range loop's variable is the next position (D086).
        bind(self);
        for inv in invariants {
            let c = self.expr(inv)?;
            self.goal("loop invariant on entry", self.src(inv.span), inv.span, &c);
        }
        let mut modified = self.modified_by(body, bind)?;
        if let Some(c) = &counter {
            modified.push(c.clone());
        }
        let entry = self.state.clone();
        // The loop only runs where an enclosing iteration has not been left.
        let outer_jump = entry.jump.as_ref().map(|j| format!("(not {j})"));
        self.path.extend(outer_jump.clone());

        // Preservation: one iteration from any state satisfying the invariants.
        self.havoc(&modified);
        bind(self);
        let mut assumed = self.invariants_now(invariants)?;
        assumed.extend(implicit(self)?);
        let c = cond(self)?;
        self.path.push(and(&assumed));
        self.path.push(c);
        bind(self);
        // A measure is at least 0 when an iteration starts, and lower at its end.
        let start_measure = match clauses.decreases {
            Some(d) => {
                let m = self.expr(d)?;
                let m = self.define("l", Sort::Int, &m);
                let text = self.src(d.span);
                self.goal(
                    "loop measure not negative",
                    text,
                    d.span,
                    &format!("(>= {m} 0)"),
                );
                Some((m, d))
            }
            None => None,
        };
        self.state.jump = None;
        self.state.broke = None;
        self.loops += 1;
        let run = self.exec(body);
        self.loops -= 1;
        run?;
        let returns = self.state.done != entry.done;
        if returns {
            self.loop_return_goals(&entry)?;
        }
        // A `break` leaves the loop in the state it reached; a `continue`
        // ends the iteration, so the invariants must hold there too.
        let broke = self.state.broke.take();
        let exit = broke.as_ref().map(|b| {
            let mut when = self.path.clone();
            when.extend(self.state.done.iter().map(|d| format!("(not {d})")));
            when.push(b.clone());
            let values: Vec<(String, String)> = modified
                .iter()
                .filter_map(|id| self.state.vars.get(id).map(|t| (id.clone(), t.clone())))
                .collect();
            (and(&when), values)
        });
        self.state.jump = broke;
        if let Some(counter) = &counter {
            let current = self.state.vars[counter].clone();
            let next = self.define("l", Sort::Int, &format!("(+ {current} 1)"));
            self.state.vars.insert(counter.clone(), next);
            bind(self);
        }
        for inv in invariants {
            let c = self.expr(inv)?;
            self.goal("loop invariant preserved", self.src(inv.span), inv.span, &c);
        }
        if let Some((m, d)) = start_measure {
            let now = self.expr(d)?;
            let text = self.src(d.span);
            self.goal(
                "loop measure decreases",
                text,
                d.span,
                &format!("(< {now} {m})"),
            );
        }
        self.path.truncate(self.path.len() - 2);

        // After the loop: only the invariants and the negated condition are
        // known, unless a `break` left it, in the state it had then.
        self.state = entry.clone();
        self.havoc(&modified);
        bind(self);
        let mut known = self.invariants_now(invariants)?;
        known.extend(implicit(self)?);
        known.push(format!("(not {})", cond(self)?));
        if let Some((when, values)) = exit {
            self.fresh += 1;
            let b = format!("b_{}", self.fresh);
            self.declare(&b, Sort::Bool);
            let mut at_break = vec![when];
            for (id, term) in values {
                at_break.push(format!("(= {} {term})", self.state.vars[&id]));
            }
            let g = self.guard();
            self.assumptions
                .push(format!("(=> (and {g} {b}) {})", and(&at_break)));
            known = vec![format!("(or {b} {})", and(&known))];
        }
        if outer_jump.is_some() {
            self.path.pop();
        }
        if !returns {
            self.assumptions
                .push(format!("(=> {} {})", self.guard(), and(&known)));
            return Ok(());
        }
        // Some iteration may have returned `rv`: then `d` holds, and so do the
        // postconditions for `rv`.
        let ret_sort = match &self.f.sig.ret {
            Some(t) => self.sort_of(t)?,
            None => Sort::Int,
        };
        self.fresh += 1;
        let (d, rv) = (format!("d_{}", self.fresh), format!("rv_{}", self.fresh));
        self.declare(&d, Sort::Bool);
        self.declare(&rv, ret_sort);
        let post: Vec<String> = self.post_of(&rv)?.into_iter().map(|g| g.3).collect();
        let g = self.guard();
        self.assumptions
            .push(format!("(=> (and {g} {d}) {})", and(&post)));
        self.assumptions
            .push(format!("(=> (and {g} (not {d})) {})", and(&known)));
        self.state.done = Some(match &entry.done {
            Some(ed) => format!("(or {ed} {d})"),
            None => d.clone(),
        });
        self.state.ret = Some(match (&entry.done, &entry.ret) {
            (Some(ed), Some(er)) => format!("(ite {ed} {er} {rv})"),
            _ => rv,
        });
        Ok(())
    }

    /// After one iteration that may have returned: the postconditions must
    /// hold for the value returned, on the paths that returned.
    fn loop_return_goals(&mut self, entry: &State) -> T<()> {
        let has_var = self
            .f
            .sig
            .params
            .iter()
            .any(|p| matches!(p, Param::Named { mutable: true, .. } | Param::VarSelf(_)));
        if has_var {
            return Err("`return` inside a loop with `var` parameters".to_string());
        }
        let done = self
            .state
            .done
            .clone()
            .unwrap_or_else(|| "false".to_string());
        let ret = self.state.ret.clone().ok_or("`return` without a value")?;
        let mut parts = self.path.clone();
        if let Some(ed) = &entry.done {
            parts.push(format!("(not {ed})"));
        }
        parts.push(done);
        let returned = and(&parts);
        for (kind, text, span, fact, _) in self.post_of(&ret)? {
            let goal = format!("(=> {returned} {fact})");
            let known = self.assumptions.len();
            self.goals.push((
                format!("{kind} (return in a loop)"),
                text,
                span,
                goal,
                known,
            ));
        }
        Ok(())
    }

    fn while_loop(
        &mut self,
        cond: &'a Expr,
        invariants: &'a [Expr],
        decreases: Option<&'a Expr>,
        body: &'a Block,
    ) -> T<()> {
        let cond_fn = move |s: &mut Self| s.expr(cond);
        let none = |_: &mut Self| -> T<Vec<String>> { Ok(Vec::new()) };
        let clauses = LoopClauses {
            invariants,
            decreases,
        };
        self.loop_at(&cond_fn, &none, clauses, body, None, &|_| {})
    }

    /// `for x in lo..hi` is a counter loop from `lo` to `hi`, with the implicit
    /// invariant `lo <= counter <= hi` (or `counter == lo` for an empty range).
    /// `for x in items` counts from 0 to `items.len()`, with `x` the item at
    /// the counter.
    fn for_loop(
        &mut self,
        var: Option<&'a Ident>,
        iter: &'a Expr,
        invariants: &'a [Expr],
        body: &'a Block,
    ) -> T<()> {
        let (lo, hi, items) = match &iter.kind {
            ExprKind::Binary {
                op: BinOp::Range,
                lhs,
                rhs,
            } => (self.expr(lhs)?, self.expr(rhs)?, None),
            _ => match self.sort_of_expr(iter)? {
                Sort::Seq(elem) => {
                    let list = self.expr(iter)?;
                    let list = self.define("l", Sort::Seq(elem.clone()), &list);
                    (
                        "0".to_string(),
                        format!("(seq.len {list})"),
                        Some((list, *elem)),
                    )
                }
                _ => return Err("`for` over something other than a range or a list".to_string()),
            },
        };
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
            let Some(id) = &var_id else {
                return;
            };
            let c = s.state.vars[&c3].clone();
            let value = match &items {
                Some((list, elem)) => s.define("l", elem.clone(), &format!("(seq.nth {list} {c})")),
                None => c,
            };
            s.state.vars.insert(id.clone(), value);
        };
        let clauses = LoopClauses {
            invariants,
            decreases: None,
        };
        self.loop_at(&cond, &implicit, clauses, body, Some(counter), &bind)
    }

    // ------------------------------------------------------------ expressions

    /// Sort of a value: the type checker's type when it is fully known;
    /// otherwise (inside the contract of a generic callee, or the invariant
    /// of a generic record) from the value itself.
    fn sort_of_expr(&mut self, e: &'a Expr) -> T<Sort> {
        if let Some(t) = self.ty_at(e.span) {
            return self.ty_sort(&t);
        }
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
                let sym = self.state.vars.get(&def.0);
                sym.and_then(|s| self.sorts.get(s))
                    .cloned()
                    .unwrap_or(Sort::Int)
            }
            ExprKind::SelfRef => match &self.self_term {
                Some((_, sort)) => sort.clone(),
                None => self
                    .state
                    .vars
                    .get(SELF)
                    .and_then(|v| self.sorts.get(v))
                    .cloned()
                    .ok_or("`self`")?,
            },
            ExprKind::Field { base, name } => {
                let base_sort = self.sort_of_expr(base)?;
                let dt = self.datatype_by_sort(&base_sort).ok_or("field access")?;
                let field = dt
                    .ctors
                    .first()
                    .and_then(|c| c.fields.iter().find(|(n, _, _)| *n == name.name));
                field.map(|(_, _, s)| s.clone()).ok_or("field access")?
            }
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Field { base, name } => {
                    let recv = self.sort_of_expr(base)?;
                    self.builtin_sort(&recv, &name.name)
                        .ok_or(format!("type of `{}`", self.src(e.span)))?
                }
                _ => return Err(format!("type of `{}`", self.src(e.span))),
            },
            _ => Sort::Int,
        })
    }

    /// The sort of a built-in method's result, from its receiver's sort.
    fn builtin_sort(&self, recv: &Sort, method: &str) -> Option<Sort> {
        match (recv, method) {
            (_, "is_some" | "is_none" | "is_ok" | "is_err") => Some(Sort::Bool),
            (Sort::Seq(_), "len") => Some(Sort::Int),
            (Sort::Seq(elem), "at") => Some((**elem).clone()),
            (Sort::Seq(_), "push") => Some(recv.clone()),
            (Sort::Data(_), "unwrap") => {
                let dt = self.datatype_by_sort(recv)?;
                dt.ctors.first()?.fields.first().map(|(_, _, s)| s.clone())
            }
            _ => None,
        }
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
            ExprKind::SelfRef => match (&self.self_term, self.state.vars.get(SELF)) {
                (Some((term, _)), _) | (None, Some(term)) => Ok(term.clone()),
                (None, None) => Err("`self`".to_string()),
            },
            ExprKind::Field { base, name } => {
                if let Some(def) = self.env.def_at(self.m, name.span).cloned() {
                    return self.item_term(&def, e.span);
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
                let (c, sort) = self.ctor_at(&def.0, e.span)?;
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
                    UnaryOp::Neg if self.sort_of_expr(operand)? == Sort::Float => {
                        format!("(fp.neg {x})")
                    }
                    UnaryOp::Neg => format!("(- {x})"),
                    UnaryOp::Not => format!("(not {x})"),
                })
            }
            ExprKind::List(items) => {
                let sort = self.sort_of_expr(e)?;
                let units: T<Vec<String>> = items
                    .iter()
                    .map(|i| self.expr(i).map(|t| format!("(seq.unit {t})")))
                    .collect();
                Ok(match units?.as_slice() {
                    [] => format!("(as seq.empty {})", sort.smt()),
                    [one] => one.clone(),
                    many => format!("(seq.++ {})", many.join(" ")),
                })
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let a = self.expr(lhs)?;
                // The right operand is only evaluated when it matters.
                let only_if = match op {
                    BinOp::And | BinOp::Implies => Some(a.clone()),
                    BinOp::Or => Some(format!("(not {a})")),
                    _ => None,
                };
                if let Some(c) = &only_if {
                    self.path.push(c.clone());
                }
                let b = self.expr(rhs);
                if only_if.is_some() {
                    self.path.pop();
                }
                let b = b?;
                let strings = matches!(
                    op,
                    BinOp::Add | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                ) && self.sort_of_expr(lhs)? == Sort::Str;
                let floats = !matches!(op, BinOp::And | BinOp::Or | BinOp::Implies)
                    && self.sort_of_expr(lhs)? == Sort::Float;
                if floats {
                    return match op {
                        BinOp::Rem => Err("`%` on floats".to_string()),
                        _ => Ok(float_op(*op, &a, &b)),
                    };
                }
                let arithmetic = matches!(
                    op,
                    BinOp::Add
                        | BinOp::Sub
                        | BinOp::Mul
                        | BinOp::Lt
                        | BinOp::Le
                        | BinOp::Gt
                        | BinOp::Ge
                );
                if arithmetic && matches!(self.sort_of_expr(lhs)?, Sort::Opaque(_)) {
                    return Err("arithmetic on a type parameter (`Num`)".to_string());
                }
                if strings {
                    return Ok(match op {
                        BinOp::Add => format!("(str.++ {a} {b})"),
                        BinOp::Lt => format!("(str.< {a} {b})"),
                        BinOp::Le => format!("(str.<= {a} {b})"),
                        BinOp::Gt => format!("(str.< {b} {a})"),
                        _ => format!("(str.<= {b} {a})"),
                    });
                }
                if matches!(op, BinOp::Div | BinOp::Rem) {
                    // The runtime stops on an integer division by zero.
                    let fact = format!("(not (= {b} 0))");
                    self.goal("nonzero divisor", self.src(e.span), e.span, &fact);
                }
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
            ExprKind::Lit(Lit::Str(text)) => Ok(smt_string(text)),
            ExprKind::Lit(Lit::Float(text)) => text
                .replace('_', "")
                .parse::<f64>()
                .map(float_literal)
                .map_err(|_| format!("floating-point literal `{text}`")),
            ExprKind::Interpolated(parts) => {
                let mut terms = Vec::new();
                for part in parts {
                    terms.push(match part {
                        StrPart::Text(text) => smt_string(text),
                        StrPart::Expr(e) => {
                            let t = self.expr(e)?;
                            match self.sort_of_expr(e)? {
                                Sort::Str => t,
                                Sort::Int => int_to_string(&t),
                                Sort::Bool => format!("(ite {t} \"true\" \"false\")"),
                                _ => return Err(format!("`{}` in a string", self.src(e.span))),
                            }
                        }
                    });
                }
                Ok(match terms.as_slice() {
                    [] => "\"\"".to_string(),
                    [one] => one.clone(),
                    many => format!("(str.++ {})", many.join(" ")),
                })
            }
            ExprKind::Try(inner) => self.try_expr(inner),
            ExprKind::Lambda { params, body, .. } => self.lambda(e, params, body),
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
                    Lit::Str(text) => smt_string(text),
                    _ => return Err("pattern on a floating-point literal".to_string()),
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
                let (c, _) = self.ctor_in(&def.0, sort)?;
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
                let (c, _) = self.ctor_at(&def.0, span)?;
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
            // A branch that never returns needs a placeholder of the right sort.
            let any = all
                .iter()
                .find_map(|(s, _)| s.ret.clone())
                .unwrap_or_default();
            let rets: Vec<String> = all
                .iter()
                .map(|(s, _)| s.ret.clone().unwrap_or_else(|| any.clone()))
                .collect();
            merged.ret = Some(ite_chain(&conds, &rets.iter().collect::<Vec<_>>()));
        }
        let flag = |f: fn(&State) -> &Option<String>| -> Option<String> {
            let parts: Vec<String> = all
                .iter()
                .map(|(s, _)| f(s).clone().unwrap_or_else(|| "false".to_string()))
                .collect();
            parts
                .iter()
                .any(|p| p != "false")
                .then(|| ite_chain(&conds, &parts.iter().collect::<Vec<_>>()))
        };
        merged.jump = flag(|s| &s.jump);
        merged.broke = flag(|s| &s.broke);
        self.state = merged;
        let values: Option<Vec<String>> = all.iter().map(|(_, v)| v.clone()).collect();
        match values {
            Some(values) => Ok(ite_chain(&conds, &values.iter().collect::<Vec<_>>())),
            // A branch used as a statement has no value; any placeholder will do.
            None => Ok("0".to_string()),
        }
    }

    /// A call of a function, a variant, a method or a static method.
    fn call(&mut self, e: &'a Expr, callee: &'a Expr, args: &'a [Arg]) -> T<String> {
        if let ExprKind::Field { base, name } = &callee.kind
            && self.env.def_at(self.m, name.span).is_none()
        {
            return match self.type_def_of(base) {
                Some(owner) => self.static_call(e, &owner, name, args),
                None => self.method_call(e, base, name, args),
            };
        }
        let target = match &callee.kind {
            ExprKind::Field { name, .. } => name.span,
            _ => callee.span,
        };
        let def = self
            .env
            .def_at(self.m, target)
            .cloned()
            .ok_or("call of a value")?;
        if def.0 == "builtin::old" {
            let [arg] = args else {
                return Err("`old` takes one argument".to_string());
            };
            let Some(old) = self.old_vars.clone() else {
                return self.expr(&arg.value);
            };
            let saved = std::mem::replace(&mut self.state.vars, old);
            let saved_self = match self.old_self.clone() {
                Some(s) => self.self_term.replace(s),
                None => self.self_term.clone(),
            };
            let v = self.expr(&arg.value);
            self.state.vars = saved;
            self.self_term = saved_self;
            return v;
        }
        if def.0.starts_with("local:") {
            // A function value: an array applied to the arguments.
            let f = self.expr(callee)?;
            let values: T<Vec<String>> = args.iter().map(|a| self.expr(&a.value)).collect();
            return Ok(format!("(select {f} {})", values?.join(" ")));
        }
        if let Some(Item::Variant { .. }) = self.env.items.get(&def) {
            let (c, sort) = self.ctor_at(&def.0, e.span)?;
            let values: T<Vec<String>> = args.iter().map(|a| self.expr(&a.value)).collect();
            let term = apply(&c.name, &values?);
            self.construction_goal(&term, &sort, e.span)?;
            return Ok(term);
        }
        let Some(Item::Fn { module, sig }) = self.env.items.get(&def) else {
            return Err(format!("call of `{}`", self.src(callee.span)));
        };
        let (module, sig): (usize, &'a FnSig) = (*module, sig);
        if let ([arg], PRED_SORTED | PRED_NONEMPTY) = (args, def.0.as_str()) {
            let list = self.expr(&arg.value)?;
            return self.predicate(&def.0, &list).ok_or("predicate".to_string());
        }
        self.invoke(e, module, sig, &def.0, args, None, None)
    }

    /// The type item a path names, when the path is a type (`List` in `List.empty()`).
    fn type_def_of(&self, e: &Expr) -> Option<DefId> {
        let span = match &e.kind {
            ExprKind::Name(_) => e.span,
            ExprKind::Field { name, .. } => name.span,
            _ => return None,
        };
        let def = self.env.def_at(self.m, span)?;
        match self.env.items.get(def)? {
            Item::Alias { module, decl } => match self.env.lower(*module, &decl.ty) {
                ty::Ty::Named(d, _) => Some(d),
                _ => None,
            },
            Item::Record { .. }
            | Item::Enum { .. }
            | Item::Extern { .. }
            | Item::Interface { .. } => Some(def.clone()),
            _ => None,
        }
    }

    fn static_call(
        &mut self,
        e: &'a Expr,
        owner: &DefId,
        name: &Ident,
        args: &'a [Arg],
    ) -> T<String> {
        let methods = self.env.methods(owner);
        let method = methods
            .iter()
            .find(|m| m.sig.name.name == name.name)
            .ok_or(format!("call of `{}`", self.src(e.span)))?;
        let (module, sig): (usize, &'a FnSig) = (method.module, method.sig);
        if sig.params.iter().any(Param::is_self) {
            return Err(format!("call of `{}`", self.src(e.span)));
        }
        let fname = format!("{}.{}", owner.0, name.name);
        let owner = Some((owner.0.clone(), method.owner_ty.clone()));
        self.invoke(e, module, sig, &fname, args, None, owner)
    }

    fn method_call(
        &mut self,
        e: &'a Expr,
        base: &'a Expr,
        name: &Ident,
        args: &'a [Arg],
    ) -> T<String> {
        let recv = self.expr(base)?;
        let sort = self.sort_of_expr(base)?;
        let owner = match &sort {
            Sort::Int => ty::INT.to_string(),
            Sort::Bool => ty::BOOL.to_string(),
            Sort::Str => ty::STRING.to_string(),
            Sort::Float => ty::FLOAT.to_string(),
            Sort::Seq(_) => ty::LIST.to_string(),
            Sort::Data(_) => self.datatype_by_sort(&sort).ok_or("method call")?.def,
            Sort::Opaque(name) => self.opaques.get(name).cloned().ok_or("method call")?,
            Sort::Fun(..) => return Err("method call on a function value".to_string()),
        };
        let methods = self.env.methods(&DefId(owner.clone()));
        let method = methods
            .iter()
            .find(|m| m.sig.name.name == name.name)
            .ok_or(format!("method `{}`", name.name))?;
        let (module, sig): (usize, &'a FnSig) = (method.module, method.sig);
        let fname = format!("{owner}.{}", name.name);
        let receiver = Some((recv, sort, base));
        let owner = Some((owner, method.owner_ty.clone()));
        self.invoke(e, module, sig, &fname, args, receiver, owner)
    }

    /// A call of `sig`, declared in `module`, verified modularly: the callee's
    /// preconditions become obligations under the current guard, and its
    /// postconditions are assumed for its result. The result of a pure call
    /// is the uninterpreted function `name` applied to the arguments, so equal
    /// calls have equal results; a built-in method of `owner` has its exact
    /// meaning instead. A `var` argument, or a `var self` receiver, gets a
    /// fresh value, also described by the postconditions.
    #[allow(clippy::too_many_arguments)]
    fn invoke(
        &mut self,
        e: &'a Expr,
        module: usize,
        sig: &'a FnSig,
        name: &str,
        args: &'a [Arg],
        receiver: Option<(String, Sort, &'a Expr)>,
        owner: Option<(String, ty::Ty)>,
    ) -> T<String> {
        let named: Vec<(&'a Ident, &'a Type, bool)> = sig
            .params
            .iter()
            .filter_map(|p| match p {
                Param::Named { name, ty, mutable } => Some((name, ty, *mutable)),
                _ => None,
            })
            .collect();
        let mut slots: Vec<Option<(String, &'a Expr)>> = vec![None; named.len()];
        for (i, a) in args.iter().enumerate() {
            let k = match &a.label {
                Some(l) => named.iter().position(|(n, _, _)| n.name == l.name),
                None => Some(i),
            };
            let slot = k
                .and_then(|k| slots.get_mut(k))
                .ok_or("too many arguments")?;
            *slot = Some((self.expr(&a.value)?, &a.value));
        }
        let actual: Vec<(String, &'a Expr)> = slots
            .into_iter()
            .collect::<Option<_>>()
            .ok_or("missing argument")?;
        let ret_sort = match self.ty_at(e.span) {
            Some(t) => self.ty_sort(&t)?,
            None => {
                let t = match &sig.ret {
                    Some(t) => self.env.lower(module, t),
                    None => ty::Ty::prim(ty::UNIT),
                };
                self.ty_sort(&t)?
            }
        };
        let terms: Vec<String> = actual.iter().map(|(t, _)| t.clone()).collect();
        let recv = receiver.as_ref().map(|(t, s, _)| (t.clone(), s.clone()));
        let exact = match &owner {
            Some((o, _)) => self.builtin(o, &sig.name.name, recv.as_ref(), &terms, &ret_sort)?,
            None => None,
        };
        // A generic callee's parameters, matched against the types at the call.
        let mut bindings = HashMap::new();
        if let (Some((_, owner_ty)), Some((_, _, base))) = (&owner, &receiver)
            && let Some(actual) = self.raw_ty(base.span)
        {
            bind_params(owner_ty, &actual, &mut bindings);
        }
        for ((_, ty, _), (_, arg)) in named.iter().zip(&actual) {
            if let Some(found) = self.raw_ty(arg.span) {
                bind_params(&self.env.lower(module, ty), &found, &mut bindings);
            }
        }
        if let (Some(ret), Some(found)) = (&sig.ret, self.raw_ty(e.span)) {
            bind_params(&self.env.lower(module, ret), &found, &mut bindings);
        }
        let var_self = sig.params.iter().any(|p| matches!(p, Param::VarSelf(_)));
        let mut inputs: Vec<(String, Sort)> = recv.iter().cloned().collect();
        for (term, arg) in &actual {
            inputs.push((term.clone(), self.sort_of_expr(arg)?));
        }
        // A call that changes something, or reaches the world through a
        // capability, can give a different result each time (D089).
        let pure = !var_self
            && named.iter().all(|(_, _, mutable)| !mutable)
            && !inputs.iter().any(|(_, s)| self.is_capability(s));
        let r = match &exact {
            Some(term) => term.clone(),
            None if pure => self.function(name, &inputs, &ret_sort),
            None => {
                self.fresh += 1;
                let r = format!("r_{}", self.fresh);
                self.declare(&r, ret_sort.clone());
                r
            }
        };

        // The callee's variables before the call (`requires`, `old`) and after it.
        let mut before = BTreeMap::new();
        let mut after = BTreeMap::new();
        let mut writes = Vec::new();
        for ((name, _, mutable), (term, arg)) in named.iter().zip(&actual) {
            let id = format!("local:{}", name.span.lo);
            before.insert(id.clone(), term.clone());
            if !mutable {
                after.insert(id, term.clone());
                continue;
            }
            let w = self.changed(arg)?;
            after.insert(id, w.clone());
            writes.push((*arg, w));
        }
        let after_self = match (&receiver, var_self) {
            (Some((_, sort, place)), true) => {
                let w = self.changed(place)?;
                writes.push((*place, w.clone()));
                Some((w, sort.clone()))
            }
            _ => recv.clone(),
        };
        let typed: Vec<(&'a Type, &String)> =
            named.iter().map(|(_, t, _)| *t).zip(&terms).collect();
        let saved = (
            std::mem::replace(&mut self.state.vars, before.clone()),
            self.old_vars.replace(before),
            std::mem::replace(&mut self.old_self, recv.clone()),
            std::mem::replace(&mut self.m, module),
            std::mem::replace(&mut self.result_sym, r.clone()),
            std::mem::replace(&mut self.self_term, recv),
            std::mem::replace(&mut self.subst, bindings),
        );
        // The callee's contract is checked where it is declared, not here.
        let goals = self.goals.len();
        let contract = self.callee_contract(sig, &typed, after, after_self, &r);
        self.goals.truncate(goals);
        let recursive = match (&sig.decreases, self.entry_measure.clone()) {
            (Some(d), Some(before)) if std::ptr::eq(sig, &self.f.sig) => Some(
                self.expr(d)
                    .map(|now| (format!("(< {now} {before})"), d.span)),
            ),
            _ => None,
        };
        self.state.vars = saved.0;
        self.old_vars = saved.1;
        self.old_self = saved.2;
        self.m = saved.3;
        self.result_sym = saved.4;
        self.self_term = saved.5;
        self.subst = saved.6;
        let (pre, post) = contract?;
        if let Some(decrease) = recursive {
            let (fact, span) = decrease?;
            let text = format!("{} (recursive call)", self.src_in(module, span));
            self.goal("measure decreases", text, e.span, &fact);
        }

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
        if !post.is_empty() {
            // Only known where the call is reached with its preconditions met.
            let mut when = vec![self.guard()];
            when.extend(pre.iter().cloned());
            self.assumptions
                .push(format!("(=> {} {})", and(&when), and(&post)));
        }
        if exact.is_none() {
            let facts = self.validity(&r, &ret_sort, 0)?;
            self.assumptions.extend(facts);
        }
        for (place, w) in writes {
            self.assign(place, w)?;
        }
        Ok(r)
    }

    /// A fresh value for a place a call changes (`var` argument or receiver).
    fn changed(&mut self, place: &'a Expr) -> T<String> {
        let sort = self.sort_of_expr(place)?;
        self.fresh += 1;
        let w = format!("w_{}", self.fresh);
        self.declare(&w, sort.clone());
        let facts = self.validity(&w, &sort, 0)?;
        self.assumptions.extend(facts);
        Ok(w)
    }

    /// `name` applied to `inputs`, declared as an uninterpreted function on
    /// first use. Its symbol also names the input sorts, so that each
    /// instantiation of a generic owner gets its own.
    fn function(&mut self, name: &str, inputs: &[(String, Sort)], ret: &Sort) -> String {
        let sorts: Vec<String> = inputs.iter().map(|(_, s)| s.smt()).collect();
        let symbol = format!("|{name}({})|", sorts.join(","));
        if self.functions.insert(symbol.clone()) {
            self.decls.push(format!(
                "(declare-fun {symbol} ({}) {})",
                sorts.join(" "),
                ret.smt()
            ));
        }
        let terms: Vec<String> = inputs.iter().map(|(t, _)| t.clone()).collect();
        apply(&symbol, &terms)
    }

    /// The callee's preconditions and postconditions, translated in the
    /// callee's module with its parameters bound to the actual arguments
    /// (`typed`), then to their values `after` the call (and `self` to
    /// `after_self`) for the postconditions.
    fn callee_contract(
        &mut self,
        sig: &'a FnSig,
        typed: &[(&'a Type, &String)],
        after: BTreeMap<String, String>,
        after_self: Option<(String, Sort)>,
        r: &str,
    ) -> T<(Vec<String>, Vec<String>)> {
        let mut pre = Vec::new();
        for (ty, term) in typed {
            pre.extend(self.constraints(self.m, ty, term)?);
        }
        for r_expr in &sig.requires {
            pre.push(self.expr(r_expr)?);
        }
        self.state.vars = after;
        self.self_term = after_self;
        let mut post = match &sig.ret {
            Some(t) => self.constraints(self.m, t, r)?,
            None => Vec::new(),
        };
        for e in &sig.ensures {
            post.push(self.expr(e)?);
        }
        Ok((pre, post))
    }

    /// The exact meaning of a built-in method of `List`, `Option` or `Result`.
    fn builtin(
        &mut self,
        owner: &str,
        method: &str,
        recv: Option<&(String, Sort)>,
        args: &[String],
        ret: &Sort,
    ) -> T<Option<String>> {
        let (r, sort) = match recv {
            Some((r, s)) => (r.as_str(), Some(s)),
            None => ("", None),
        };
        let a0 = args.first().map(String::as_str).unwrap_or("");
        let variant = |v: &str| format!("{owner}::{v}");
        Ok(match (owner, method, sort) {
            (ty::STRING, "len", Some(_)) => Some(format!("(str.len {r})")),
            (ty::INT, "to_string", Some(_)) => Some(int_to_string(r)),
            (ty::LIST, "len", Some(_)) => Some(format!("(seq.len {r})")),
            (ty::LIST, "at", Some(_)) => Some(format!("(seq.nth {r} {a0})")),
            (ty::LIST, "push", Some(_)) => Some(format!("(seq.++ {r} (seq.unit {a0}))")),
            (ty::LIST, "empty" | "with_capacity", None) => {
                Some(format!("(as seq.empty {})", ret.smt()))
            }
            (ty::LIST, "first", Some(_)) => {
                let (some, _) = self.ctor_in(&format!("{}::Some", ty::OPTION), ret)?;
                let (none, _) = self.ctor_in(&format!("{}::None", ty::OPTION), ret)?;
                Some(format!(
                    "(ite (> (seq.len {r}) 0) ({} (seq.nth {r} 0)) {})",
                    some.name, none.name
                ))
            }
            (ty::OPTION | ty::RESULT, "is_some" | "is_none" | "is_ok" | "is_err", Some(s)) => {
                let name = match method {
                    "is_some" => "Some",
                    "is_none" => "None",
                    "is_ok" => "Ok",
                    _ => "Err",
                };
                let (c, _) = self.ctor_in(&variant(name), s)?;
                Some(format!("((_ is {}) {r})", c.name))
            }
            (ty::OPTION | ty::RESULT, "unwrap", Some(s)) => {
                let name = if owner == ty::OPTION { "Some" } else { "Ok" };
                let (c, _) = self.ctor_in(&variant(name), s)?;
                let (_, sel, _) = c.fields.first().ok_or("payload")?;
                Some(format!("({sel} {r})"))
            }
            _ => None,
        })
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
        TypeKind::Named { path, args } => {
            let def = path.iter().rev().find_map(|i| env.def_at(m, i.span));
            match def.and_then(|d| env.items.get(d)) {
                Some(Item::Alias { module, decl }) => has_refinement(env, *module, &decl.ty),
                _ => args.iter().any(|a| has_refinement(env, m, a)),
            }
        }
        _ => false,
    }
}

/// True when the type has no generic parameter, inference variable or error.
/// Records what each generic parameter in `declared` stands for in `actual`.
pub(crate) fn bind_params(declared: &ty::Ty, actual: &ty::Ty, out: &mut HashMap<String, ty::Ty>) {
    match (declared, actual) {
        (ty::Ty::Param(id, _), found) => {
            out.entry(id.clone()).or_insert_with(|| found.clone());
        }
        (ty::Ty::Named(d, xs), ty::Ty::Named(e, ys)) if d == e => {
            xs.iter().zip(ys).for_each(|(x, y)| bind_params(x, y, out));
        }
        (ty::Ty::Fn(xs, r), ty::Ty::Fn(ys, q)) => {
            xs.iter().zip(ys).for_each(|(x, y)| bind_params(x, y, out));
            bind_params(r, q, out);
        }
        _ => {}
    }
}

/// What a loop promises: its invariants, and an optional termination measure.
struct LoopClauses<'a> {
    invariants: &'a [Expr],
    decreases: Option<&'a Expr>,
}

/// A key for a datatype instantiation: `std.prelude::Option<Int>`.
fn type_key(def: &str, args: &[ty::Ty]) -> String {
    if args.is_empty() {
        return def.to_string();
    }
    let args: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
    format!("{def}<{}>", args.join(","))
}

/// A string literal in SMT-LIB: `"` doubled, anything but printable ASCII as `\u{..}`.
fn smt_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\"\""),
            ' '..='~' if c != '\\' => out.push(c),
            _ => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
        }
    }
    out.push('"');
    out
}

/// What `Int.to_string` and interpolation print: the decimal digits, with a
/// leading `-` for a negative number.
fn int_to_string(t: &str) -> String {
    format!("(ite (>= {t} 0) (str.from_int {t}) (str.++ \"-\" (str.from_int (- {t}))))")
}

/// True if the SMT term `text` mentions the symbol `name` (not just a longer
/// symbol starting with it).
fn mentions(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(i, _)| {
        let after = text[i + name.len()..].chars().next();
        let before = text[..i].chars().next_back();
        let symbol = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        !symbol(after) && !symbol(before)
    })
}

/// `body` for every index `q` of the sequence `seq`.
fn forall_index(q: &str, seq: &str, body: &str) -> String {
    format!("(forall (({q} Int)) (=> (and (<= 0 {q}) (< {q} (seq.len {seq}))) {body}))")
}

/// A `Float` operation, rounding to nearest-even like the runtime.
/// `==` is IEEE equality: `NaN` is unequal to itself, and `-0.0 == 0.0`.
fn float_op(op: BinOp, a: &str, b: &str) -> String {
    match op {
        BinOp::Add => format!("(fp.add RNE {a} {b})"),
        BinOp::Sub => format!("(fp.sub RNE {a} {b})"),
        BinOp::Mul => format!("(fp.mul RNE {a} {b})"),
        BinOp::Div => format!("(fp.div RNE {a} {b})"),
        BinOp::Eq => format!("(fp.eq {a} {b})"),
        BinOp::Ne => format!("(not (fp.eq {a} {b}))"),
        BinOp::Lt => format!("(fp.lt {a} {b})"),
        BinOp::Le => format!("(fp.leq {a} {b})"),
        BinOp::Gt => format!("(fp.gt {a} {b})"),
        _ => format!("(fp.geq {a} {b})"),
    }
}

/// The exact double `x`, from its bits.
fn float_literal(x: f64) -> String {
    let bits = x.to_bits();
    format!(
        "(fp #b{} #b{:011b} #b{:052b})",
        bits >> 63,
        (bits >> 52) & 0x7ff,
        bits & ((1 << 52) - 1)
    )
}

/// A float from the solver's model: `(fp #b0 #b10000000000 #x8000000000000)`,
/// `(_ +zero 11 53)`, `(_ NaN 11 53)`...
fn model_float(items: &[Sexp]) -> Option<String> {
    let atom = |s: &Sexp| match s {
        Sexp::Atom(a) => Some(a.clone()),
        Sexp::List(_) => None,
    };
    let bits = |s: &Sexp| -> Option<u64> {
        let a = atom(s)?;
        match (a.strip_prefix("#b"), a.strip_prefix("#x")) {
            (Some(b), _) => u64::from_str_radix(b, 2).ok(),
            (_, Some(x)) => u64::from_str_radix(x, 16).ok(),
            _ => None,
        }
    };
    let x = match items {
        [head, sign, exp, sig] if atom(head)? == "fp" => {
            f64::from_bits(bits(sign)? << 63 | bits(exp)? << 52 | bits(sig)?)
        }
        [head, kind, _, _] if atom(head)? == "_" => match atom(kind)?.as_str() {
            "+zero" => 0.0,
            "-zero" => -0.0,
            "+oo" => f64::INFINITY,
            "-oo" => f64::NEG_INFINITY,
            "NaN" => f64::NAN,
            _ => return None,
        },
        _ => return None,
    };
    Some(match x {
        x if x.is_nan() => "NaN".to_string(),
        x if x.is_infinite() && x > 0.0 => "infinity".to_string(),
        x if x.is_infinite() => "-infinity".to_string(),
        x if x != 0.0 && (x.abs() >= 1e16 || x.abs() < 1e-6) => format!("{x:e}"),
        x if x == x.trunc() => format!("{x:.1}"),
        x => format!("{x}"),
    })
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

fn script(decls: &[String], assumptions: &[String], goal: &str) -> String {
    let mut out = String::from("(set-option :produce-models true)\n(set-logic ALL)\n");
    for d in decls {
        out.push_str(d);
        out.push('\n');
    }
    for a in assumptions {
        out.push_str(&format!("(assert {a})\n"));
    }
    out.push_str(&format!(
        "(assert (not {goal}))\n(check-sat)\n(get-model)\n"
    ));
    out
}

/// W0500 for an obligation the solver refuted: it can fail, as the
/// counterexample shows. A warning, since the check still runs at runtime.
pub fn refutation(o: &Obligation) -> Option<crate::Diagnostic> {
    let Status::Failed { counterexample } = &o.status else {
        return None;
    };
    let values: Vec<String> = counterexample
        .iter()
        .map(|(n, v)| format!("{n} = {v}"))
        .collect();
    let example = match values.is_empty() {
        true => String::new(),
        false => format!(", for example with {}", values.join(", ")),
    };
    let message = format!("`{}` {} `{}` can fail{example}", o.function, o.kind, o.text);
    let d = crate::Diagnostic::warning(crate::diagnostic::codes::REFUTED, o.span, message)
        .with_help("fix the body, or strengthen a `requires` or a loop invariant; until it is proved, the check runs at runtime");
    Some(d)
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

/// Splits solver output into parentheses, string literals and atoms.
fn sexp_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '(' | ')' => out.push(c.to_string()),
            '"' => {
                let mut lit = String::from('"');
                while let Some(d) = chars.next() {
                    lit.push(d);
                    if d == '"' {
                        if chars.peek() == Some(&'"') {
                            lit.push(chars.next().unwrap_or('"'));
                        } else {
                            break;
                        }
                    }
                }
                out.push(lit);
            }
            c if c.is_whitespace() => {}
            _ => {
                let mut atom = c.to_string();
                while let Some(&d) = chars.peek() {
                    if d.is_whitespace() || d == '(' || d == ')' {
                        break;
                    }
                    atom.push(d);
                    chars.next();
                }
                out.push(atom);
            }
        }
    }
    out
}

/// An SMT-LIB string literal shown as a Writ one.
fn writ_string(lit: &str) -> String {
    let inner = &lit[1..lit.len().saturating_sub(1).max(1)];
    let mut text = String::new();
    let mut rest = inner.replace("\"\"", "\"");
    while let Some(at) = rest.find("\\u{") {
        text.push_str(&rest[..at]);
        let tail = &rest[at + 3..];
        let end = tail.find('}').unwrap_or(0);
        match u32::from_str_radix(&tail[..end], 16)
            .ok()
            .and_then(char::from_u32)
        {
            Some(c) => text.push(c),
            None => text.push_str("\\u{"),
        }
        rest = tail[end + 1..].to_string();
    }
    text.push_str(&rest);
    format!("\"{}\"", crate::token::escape(&text, false))
}

fn parse_sexps(text: &str) -> Vec<Sexp> {
    let mut stack: Vec<Vec<Sexp>> = vec![Vec::new()];
    for t in sexp_tokens(text) {
        match t.as_str() {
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
                    top.push(Sexp::Atom(t));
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
        Sexp::Atom(a) if a.starts_with('"') => writ_string(a),
        // A value of an uninterpreted sort: `I_Random!val!0` is `<Random #0>`.
        Sexp::Atom(a) if a.contains("!val!") => {
            let (sort, n) = a.split_once("!val!").unwrap_or((a, "0"));
            let name = sort.split_once('_').map_or(sort, |(_, rest)| rest);
            format!("<{name} #{n}>")
        }
        Sexp::Atom(a) => ctor(a).map_or_else(|| a.clone(), |(_, writ, _)| writ.clone()),
        Sexp::List(items) if model_float(items).is_some() => model_float(items).unwrap_or_default(),
        Sexp::List(items) => match items.as_slice() {
            [Sexp::Atom(minus), x] if minus == "-" => format!("-{}", show_value(x, ctors)),
            [Sexp::Atom(head), ..] if head.starts_with("seq.") => {
                let mut items = Vec::new();
                seq_items(v, ctors, &mut items);
                format!("[{}]", items.join(", "))
            }
            [Sexp::Atom(kw), Sexp::Atom(empty), _] if kw == "as" && empty == "seq.empty" => {
                "[]".to_string()
            }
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

/// The items of a sequence value: `(seq.++ (seq.unit 1) (seq.unit 2))`.
fn seq_items(v: &Sexp, ctors: &[(String, String, Vec<String>)], out: &mut Vec<String>) {
    let Sexp::List(items) = v else {
        return;
    };
    match items.as_slice() {
        [Sexp::Atom(head), x] if head == "seq.unit" => out.push(show_value(x, ctors)),
        [Sexp::Atom(head), parts @ ..] if head == "seq.++" => {
            parts.iter().for_each(|p| seq_items(p, ctors, out));
        }
        _ => {}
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
