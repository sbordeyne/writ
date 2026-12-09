//! Static verification of contracts (M5, first part). Each obligation (an
//! `ensures`, a result refinement, or a callee's precondition at a call site)
//! is translated to SMT-LIB and given to an SMT solver: the negated goal is
//! unsatisfiable when the obligation holds, and a model is a counterexample.
//!
//! Supported for now: functions over `Int` and `Bool` (aliases included) whose
//! body is built from `let`, `if`/`else`, arithmetic, comparisons, logic and
//! calls. A call is verified modularly: its result is assumed to satisfy the
//! callee's contract, and the callee's preconditions become obligations.

use crate::ast::*;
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
    /// `ensures`, `result refinement`, or `precondition of <callee>`.
    pub kind: String,
    /// The source text of the property.
    pub text: String,
    pub span: Span,
    /// The SMT-LIB script; empty when the function is unsupported.
    pub smt: String,
    pub status: Status,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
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

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Int,
    Bool,
}

impl Sort {
    fn smt(self) -> &'static str {
        match self {
            Sort::Int => "Int",
            Sort::Bool => "Bool",
        }
    }
}

type T<X> = Result<X, String>;

/// Builds the obligations of every function of `module`.
pub(crate) fn obligations(env: &Env, module: usize) -> Vec<Obligation> {
    let mut out = Vec::new();
    for decl in &env.modules[module].ast.decls {
        if let DeclKind::Fn(f) = &decl.kind {
            out.extend(Fn::new(env, module, f).obligations());
        }
    }
    out
}

/// What the translation of one function collects.
struct Fn<'e, 'a> {
    env: &'e Env<'a>,
    m: usize,
    f: &'a FnDecl,
    /// Declarations shared by every obligation: parameters, lets, call results.
    decls: Vec<String>,
    /// Facts assumed by every obligation: parameter refinements, `requires`,
    /// callee contracts (under their path condition).
    assumptions: Vec<String>,
    /// Preconditions found at call sites: (callee, text, span, goal under path).
    call_goals: Vec<(String, String, Span, String)>,
    /// Current path condition: guards of the enclosing `if` branches.
    path: Vec<String>,
    fresh: usize,
    /// SMT term for each local binding id (`local:<offset>`).
    params: Vec<(String, String)>,
    /// Sort of each declared symbol.
    sorts: HashMap<String, Sort>,
    /// What `result` stands for: the function's result, or a call's result.
    result_sym: String,
}

impl<'e, 'a> Fn<'e, 'a> {
    fn new(env: &'e Env<'a>, m: usize, f: &'a FnDecl) -> Self {
        Fn {
            env,
            m,
            f,
            decls: Vec::new(),
            assumptions: Vec::new(),
            call_goals: Vec::new(),
            path: Vec::new(),
            fresh: 0,
            params: Vec::new(),
            sorts: HashMap::new(),
            result_sym: "result".to_string(),
        }
    }

    fn src(&self, span: Span) -> String {
        self.env.modules[self.m]
            .src
            .get(span.lo..span.hi)
            .unwrap_or("?")
            .to_string()
    }

    fn obligation(
        &self,
        kind: &str,
        text: String,
        span: Span,
        smt: String,
        status: Status,
    ) -> Obligation {
        Obligation {
            function: self.f.sig.name.name.clone(),
            kind: kind.to_string(),
            text,
            span,
            smt,
            status,
        }
    }

    /// Every obligation of the function, or one `unsupported` entry per
    /// property when the function falls outside the supported fragment.
    fn obligations(mut self) -> Vec<Obligation> {
        let sig = &self.f.sig;
        let mut goals: Vec<(&str, String, Span)> = Vec::new();
        if let Some(ret) = &sig.ret
            && has_refinement(self.env, self.m, ret)
        {
            goals.push(("result refinement", self.src(ret.span), ret.span));
        }
        for e in &sig.ensures {
            goals.push(("ensures", self.src(e.span), e.span));
        }
        let base = match self.build() {
            Ok(()) => (self.decls.clone(), self.assumptions.clone()),
            Err(reason) => {
                return goals
                    .into_iter()
                    .map(|(kind, text, span)| {
                        let status = Status::Unsupported {
                            reason: reason.clone(),
                        };
                        self.obligation(kind, text, span, String::new(), status)
                    })
                    .collect();
            }
        };
        let mut out = Vec::new();
        for (kind, text, span) in goals {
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
                Ok((goal, extra_decls, extra_assumptions)) => (
                    script(&base, &extra_decls, &extra_assumptions, &goal),
                    Status::Pending,
                ),
                Err(reason) => (String::new(), Status::Unsupported { reason }),
            };
            out.push(self.obligation(kind, text, span, smt, status));
        }
        for (callee, text, span, goal) in &self.call_goals {
            let smt = script(&base, &[], &[], goal);
            out.push(self.obligation(
                &format!("precondition of {callee}"),
                text.clone(),
                *span,
                smt,
                Status::Pending,
            ));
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
    /// defines `result` from the body.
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
            self.decls
                .push(format!("(declare-const {sym} {})", sort.smt()));
            self.sorts.insert(sym.clone(), sort);
            self.params
                .push((format!("local:{}", name.span.lo), sym.clone()));
            for c in self.constraints(self.m, ty, &sym)? {
                self.assumptions.push(c);
            }
        }
        for r in &sig.requires {
            let c = self.expr(r)?;
            self.assumptions.push(c);
        }
        let ret_sort = match &sig.ret {
            Some(t) => self.sort_of(t)?,
            None => return Err("returns `Unit`".to_string()),
        };
        let body = self.block(&self.f.body)?;
        self.decls
            .push(format!("(define-fun result () {} {body})", ret_sort.smt()));
        Ok(())
    }

    fn sort_of(&self, t: &Type) -> T<Sort> {
        match self.env.lower(self.m, t) {
            ty if ty.is(ty::INT) => Ok(Sort::Int),
            ty if ty.is(ty::BOOL) => Ok(Sort::Bool),
            other => Err(format!("type `{other}`")),
        }
    }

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
            RefinementKind::Compare { op, value } => {
                let v = self.expr(value);
                v.map(|v| format!("({} {subject} {v})", cmp(*op)))
            }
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

    // ------------------------------------------------------------ bodies

    fn block(&mut self, b: &'a Block) -> T<String> {
        let Some((last, init)) = b.stmts.split_last() else {
            return Err("empty body".to_string());
        };
        for s in init {
            match &s.kind {
                StmtKind::Let {
                    mutable: false,
                    name,
                    value,
                    ..
                } => {
                    let v = self.expr(value)?;
                    let sort = self.sort_of_expr(value)?;
                    let sym = format!("l_{}", name.span.lo);
                    self.decls
                        .push(format!("(define-fun {sym} () {} {v})", sort.smt()));
                    self.sorts.insert(sym.clone(), sort);
                    self.params.push((format!("local:{}", name.span.lo), sym));
                }
                StmtKind::Note(_) => {}
                StmtKind::Let { .. } => return Err("`var`".to_string()),
                StmtKind::While { .. } | StmtKind::For { .. } => return Err("loop".to_string()),
                StmtKind::Return(_) => return Err("`return`".to_string()),
                StmtKind::Assign { .. } => return Err("assignment".to_string()),
                _ => return Err("statement".to_string()),
            }
        }
        match &last.kind {
            StmtKind::Expr(e) => self.expr(e),
            StmtKind::Return(Some(e)) => self.expr(e),
            _ => Err("body does not end with an expression".to_string()),
        }
    }

    /// Sort of a `let` value: from the type checker's view of literals and operators.
    fn sort_of_expr(&self, e: &Expr) -> T<Sort> {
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
                let def = self.env.def_at(self.m, e.span).ok_or("unresolved name")?;
                let sym = self
                    .params
                    .iter()
                    .find(|(id, _)| *id == def.0)
                    .map(|(_, s)| s.as_str());
                sym.and_then(|s| self.sorts.get(s))
                    .copied()
                    .unwrap_or(Sort::Int)
            }
            ExprKind::Call { callee, .. } => {
                let def = self
                    .env
                    .def_at(self.m, callee.span)
                    .ok_or("call of something that is not a function")?;
                match self.env.items.get(def) {
                    Some(Item::Fn { module, sig }) => match &sig.ret {
                        Some(t) if self.env.lower(*module, t).is(ty::BOOL) => Sort::Bool,
                        _ => Sort::Int,
                    },
                    _ => return Err("call of something that is not a function".to_string()),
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
                if let Some((_, sym)) = self.params.iter().find(|(id, _)| *id == def.0) {
                    return Ok(sym.clone());
                }
                match self.env.items.get(&def) {
                    Some(Item::Const { module, decl }) => {
                        let saved = self.m;
                        self.m = *module;
                        let v = self.expr(&decl.value);
                        self.m = saved;
                        v
                    }
                    _ => Err(format!("`{}`", self.src(e.span))),
                }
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
                else_block: Some(else_block),
            } => {
                let mut conds = Vec::new();
                let mut values = Vec::new();
                for b in branches {
                    let c = self.expr(&b.cond)?;
                    let negated: Vec<String> = conds.iter().map(|c| format!("(not {c})")).collect();
                    self.path.extend(negated.iter().cloned());
                    self.path.push(c.clone());
                    let v = self.block(&b.body);
                    self.path.truncate(self.path.len() - negated.len() - 1);
                    values.push(v?);
                    conds.push(c);
                }
                let negated: Vec<String> = conds.iter().map(|c| format!("(not {c})")).collect();
                self.path.extend(negated.iter().cloned());
                let otherwise = self.block(else_block);
                self.path.truncate(self.path.len() - negated.len());
                let mut out = otherwise?;
                for (c, v) in conds.iter().zip(values).rev() {
                    out = format!("(ite {c} {v} {out})");
                }
                Ok(out)
            }
            ExprKind::Call { callee, args } => self.call(e, callee, args),
            ExprKind::Lit(_) => Err("non-numeric literal".to_string()),
            ExprKind::If { .. } => Err("`if` without `else`".to_string()),
            ExprKind::Match { .. } => Err("`match`".to_string()),
            ExprKind::Field { .. } => Err("field or method access".to_string()),
            ExprKind::Hole(_) => Err("typed hole".to_string()),
            _ => Err(format!("`{}`", self.src(e.span))),
        }
    }

    /// A call: a fresh result, assumed to satisfy the callee's contract; the
    /// callee's preconditions become obligations under the current path.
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
        self.fresh += 1;
        let r = format!("r_{}", self.fresh);
        let ret_ty = sig
            .ret
            .as_ref()
            .ok_or("call of a function returning `Unit`")?;
        let ret_sort = match self.env.lower(module, ret_ty) {
            t if t.is(ty::INT) => Sort::Int,
            t if t.is(ty::BOOL) => Sort::Bool,
            other => return Err(format!("call returning `{other}`")),
        };
        self.decls
            .push(format!("(declare-const {r} {})", ret_sort.smt()));

        // The callee's contract, written in terms of the actual arguments.
        let saved_params = std::mem::take(&mut self.params);
        let saved_m = self.m;
        self.m = module;
        for (name, _) in &named {
            let value = actual
                .get(&name.name)
                .cloned()
                .ok_or(format!("missing argument `{}`", name.name))?;
            self.params.push((format!("local:{}", name.span.lo), value));
        }
        let saved_result = std::mem::replace(&mut self.result_sym, r.clone());
        let contract = self.callee_contract(module, sig, &named, &actual, ret_ty, &r);
        self.m = saved_m;
        self.params = saved_params;
        self.result_sym = saved_result;
        let (pre, post) = contract?;

        let path = and(&self.path);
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
            self.call_goals.push((
                sig.name.name.clone(),
                text,
                e.span,
                format!("(=> {path} {})", and(&pre)),
            ));
        }
        if !post.is_empty() {
            self.assumptions.push(format!("(=> {path} {})", and(&post)));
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

    fn src_in(&self, m: usize, span: Span) -> String {
        self.env.modules[m]
            .src
            .get(span.lo..span.hi)
            .unwrap_or("?")
            .to_string()
    }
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
    for o in obligations
        .iter_mut()
        .filter(|o| o.status == Status::Pending)
    {
        o.status = run(solver, &o.smt);
    }
}

fn run(solver: &str, smt: &str) -> Status {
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
            counterexample: model(&text),
        },
        Some("unknown") => Status::Unknown {
            reason: "the solver gave up".to_string(),
        },
        _ => Status::Unknown {
            reason: format!("unexpected solver output: {}", text.trim()),
        },
    }
}

/// Parameter values from a model: `(define-fun v_a () Int (- 3))` gives `a = -3`.
fn model(text: &str) -> Vec<(String, String)> {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = Vec::new();
    for part in flat.split("(define-fun ").skip(1) {
        let Some((name, rest)) = part.split_once(' ') else {
            continue;
        };
        let Some(param) = name.strip_prefix("v_") else {
            continue;
        };
        let value = rest
            .trim_start_matches("() Int ")
            .trim_start_matches("() Bool ")
            .split(')')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        let value = match value.strip_prefix("(- ") {
            Some(n) => format!("-{n}"),
            None => value,
        };
        out.push((param.to_string(), value));
    }
    out.sort();
    out
}
