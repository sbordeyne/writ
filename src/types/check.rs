//! Bidirectional type checking of one module. Signatures are mandatory, so
//! every function is checked on its own: `check` pushes the expected type
//! down, `infer` computes a type bottom-up, and inference variables (solved
//! by unification) fill in generics and unannotated lambda parameters.

use super::env::{Env, Item, MethodRef};
use super::exhaust;
use super::ty::{self, Infer, Ty};
use super::{Hole, TypeOutput};
use crate::ast::*;
use crate::diagnostic::{Diagnostic, Edit, codes};
use crate::fmt::format_fn_sig;
use crate::resolve::DefId;
use crate::span::Span;
use crate::suggest::closest;
use std::collections::HashMap;

/// Methods that configure a capability fake, callable only in `test` blocks (E0404).
const TEST_ONLY_METHODS: &[&str] = &[
    "std.net::Net::stub",
    "std.net::Net::script",
    "std.net::Net::sent",
    "std.net::Net::stub_host",
    "std.console::Console::feed",
    "std.console::Console::output",
    "std.console::Console::errors",
    "std.env::Env::set",
    "std.env::Env::set_args",
];

pub(crate) fn check_module(env: &Env, m: usize) -> TypeOutput {
    let mut out = TypeOutput::default();
    for decl in &env.modules[m].ast.decls {
        match &decl.kind {
            DeclKind::Fn(f) => Fcx::new(env, m, &mut out).fn_sig(&f.sig, None, Some(&f.body)),
            DeclKind::ExternFn(sig) => Fcx::new(env, m, &mut out).fn_sig(sig, None, None),
            DeclKind::Const(c) => {
                let mut fcx = Fcx::new(env, m, &mut out);
                fcx.refinements(&c.ty);
                let t = env.lower(m, &c.ty);
                fcx.check(&c.value, &t);
                fcx.finish();
            }
            DeclKind::Record(r) => {
                let owner = r
                    .owner
                    .iter()
                    .map(|o| format!("{}::", o.name))
                    .collect::<String>();
                let def = DefId(format!(
                    "{}::{owner}{}",
                    module_name(env, m, &r.name),
                    r.name.name
                ));
                let self_ty = Ty::Named(def.clone(), env.type_params(&def));
                let mut fcx = Fcx::new(env, m, &mut out);
                fcx.self_ty = Some(self_ty);
                r.fields.iter().for_each(|f| fcx.refinements(&f.ty));
                for f in &r.fields {
                    attributes(&f.attributes, &f.name.name, &mut fcx);
                }
                for inv in &r.invariants {
                    fcx.check(inv, &Ty::prim(ty::BOOL));
                }
                fcx.finish();
            }
            DeclKind::Interface(i) => {
                let def = DefId(format!("{}::{}", module_name(env, m, &i.name), i.name.name));
                let self_ty = Ty::Named(def.clone(), env.type_params(&def));
                for sig in &i.methods {
                    Fcx::new(env, m, &mut out).fn_sig(sig, Some(self_ty.clone()), None);
                }
            }
            DeclKind::Impl(imp) => {
                let self_ty = env.lower(m, &imp.target);
                for method in &imp.methods {
                    let body = (!method.external).then_some(&method.decl.body);
                    Fcx::new(env, m, &mut out).fn_sig(
                        &method.decl.sig,
                        Some(self_ty.clone()),
                        body,
                    );
                }
                check_impl_completeness(env, m, imp, &mut out.diagnostics);
            }
            DeclKind::Test(t) => {
                let mut fcx = Fcx::new(env, m, &mut out);
                fcx.in_test = true;
                for param in &t.params {
                    if let Param::Named { name, ty, .. } = param {
                        let t = env.lower(m, ty);
                        fcx.bind(&name.name, name.span, t);
                    }
                }
                fcx.rets.push(Ty::prim(ty::UNIT));
                fcx.block(&t.body, None);
                fcx.finish();
            }
            DeclKind::TypeAlias(t) => {
                let mut fcx = Fcx::new(env, m, &mut out);
                fcx.refinements(&t.ty);
                fcx.finish();
            }
            DeclKind::Enum(e) => {
                let mut fcx = Fcx::new(env, m, &mut out);
                for v in &e.variants {
                    match &v.payload {
                        VariantPayload::Unit => {}
                        VariantPayload::Positional(t) => fcx.refinements(t),
                        VariantPayload::Fields(fields) => {
                            fields.iter().for_each(|f| fcx.refinements(&f.ty))
                        }
                    }
                }
                fcx.finish();
            }
            DeclKind::ExternType(_) => {}
        }
    }
    out.diagnostics.sort_by_key(|d| (d.span.lo, d.code));
    out
}

/// The module name a declaration of module `m` lives in, from a reference to
/// its own name (every declaration name is a def of its module).
fn module_name(env: &Env, m: usize, _name: &Ident) -> String {
    env.module_names[m].clone()
}

struct PendingHole {
    span: Span,
    name: Option<String>,
    expected: Ty,
    in_scope: Vec<(String, String)>,
}

struct Fcx<'e, 'a, 'o> {
    env: &'e Env<'a>,
    m: usize,
    infer: Infer,
    locals: HashMap<String, Ty>,
    /// Return types: the function's, then one per enclosing lambda.
    rets: Vec<Ty>,
    self_ty: Option<Ty>,
    /// True inside a `test` block, where test-only methods may be called.
    in_test: bool,
    /// The method's receiver parameter: its span, and whether it is `var self`.
    receiver: Option<(Span, bool)>,
    /// Locals in scope, innermost frame last: (name, id).
    frames: Vec<Vec<(String, String)>>,
    /// Index in `frames` of the first frame of each enclosing lambda.
    lambda_frames: Vec<usize>,
    /// Spans of calls whose callee only computes its result (W0202).
    pure_calls: std::collections::HashSet<Span>,
    /// Result types of `fail` calls: `Unit` where nothing else fixes them.
    fail_results: Vec<Ty>,
    holes: Vec<PendingHole>,
    /// Unannotated `let` bindings, checked for unsolved types at the end: (name, span, type).
    inferred_lets: Vec<(String, Span, Ty)>,
    /// Generic bounds to check once inference is done: (type, interface, call site).
    obligations: Vec<(Ty, DefId, Span)>,
    /// The type of each expression checked so far, zonked into the output at the end.
    types: Vec<(Span, Ty)>,
    out: &'o mut TypeOutput,
}

fn lid(span: Span) -> String {
    format!("local:{}", span.lo)
}

impl<'e, 'a, 'o> Fcx<'e, 'a, 'o> {
    fn new(env: &'e Env<'a>, m: usize, out: &'o mut TypeOutput) -> Self {
        Fcx {
            env,
            m,
            infer: Infer::default(),
            locals: HashMap::new(),
            rets: Vec::new(),
            self_ty: None,
            in_test: false,
            receiver: None,
            frames: vec![Vec::new()],
            lambda_frames: Vec::new(),
            pure_calls: std::collections::HashSet::new(),
            fail_results: Vec::new(),
            holes: Vec::new(),
            obligations: Vec::new(),
            inferred_lets: Vec::new(),
            types: Vec::new(),
            out,
        }
    }

    // ------------------------------------------------------------ helpers

    fn src(&self) -> &'a str {
        self.env.modules[self.m].src
    }

    fn def_at(&self, span: Span) -> Option<DefId> {
        self.env.def_at(self.m, span).cloned()
    }

    fn show(&self, t: &Ty) -> String {
        self.infer.zonk(t).to_string()
    }

    fn report(&mut self, d: Diagnostic) {
        self.out.diagnostics.push(d);
    }

    fn error(&mut self, code: &'static str, span: Span, message: String) {
        self.report(Diagnostic::error(code, span, message));
    }

    fn bind(&mut self, name: &str, span: Span, t: Ty) {
        let id = lid(span);
        self.locals.insert(id.clone(), t);
        if let Some(frame) = self.frames.last_mut() {
            frame.push((name.to_string(), id));
        }
    }

    /// Whether a function only computes its result: it changes no argument
    /// (`var`), takes no capability and no function, which could act.
    fn pure_sig(&self, module: usize, sig: &FnSig) -> bool {
        sig.ret.is_some()
            && sig.params.iter().all(|p| match p {
                Param::SelfParam(_) => true,
                Param::VarSelf(_) => false,
                Param::Named { ty, mutable, .. } => {
                    let t = self.env.lower(module, ty);
                    !*mutable
                        && !matches!(t, Ty::Fn(..))
                        && !super::caps::mentions_capability(self.env, &t)
                }
            })
    }

    /// W0202: a statement that calls a pure function and drops its result.
    fn unused_result(&mut self, e: &Expr, t: &Ty) {
        let ExprKind::Call { callee, .. } = &e.kind else {
            return;
        };
        if !self.pure_calls.contains(&e.span) {
            return;
        }
        let t = self.infer.zonk(t);
        if matches!(&t, Ty::Error | Ty::Var(_)) || t == Ty::prim(ty::UNIT) {
            return;
        }
        let name = match &callee.kind {
            ExprKind::Field { name, .. } => name.name.clone(),
            ExprKind::Name(n) => n.clone(),
            _ => return,
        };
        let message = format!(
            "the result of `{name}` is dropped: it returns `{}` and changes nothing, so this line has no effect",
            self.show(&t)
        );
        let help = match &callee.kind {
            ExprKind::Field { base, .. } if matches!(base.kind, ExprKind::Name(_)) => format!(
                "keep it, e.g. `{0} = {0}.{name}(...)`, or remove the call",
                match &base.kind {
                    ExprKind::Name(b) => b.as_str(),
                    _ => "x",
                }
            ),
            _ => "keep the result in a binding, or remove the call".to_string(),
        };
        self.report(Diagnostic::warning(codes::UNUSED_RESULT, e.span, message).with_help(help));
    }

    /// Whether local `id` was bound outside the innermost enclosing lambda.
    fn captured(&self, id: &str) -> bool {
        let Some(&lambda) = self.lambda_frames.last() else {
            return false;
        };
        self.frames
            .iter()
            .rposition(|f| f.iter().any(|(_, i)| i == id))
            .is_some_and(|i| i < lambda)
    }

    fn scoped<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.frames.push(Vec::new());
        let r = f(self);
        self.frames.pop();
        r
    }

    /// Instantiates generic parameters with fresh variables, and records their
    /// bounds as obligations checked at the end of the function.
    fn fresh_map(&mut self, ids: &[String], span: Span) -> HashMap<String, Ty> {
        let mut map = HashMap::new();
        for id in ids {
            let var = self.infer.fresh();
            for iface in self.env.bounds.get(id).into_iter().flatten() {
                self.obligations.push((var.clone(), iface.clone(), span));
            }
            map.insert(id.clone(), var);
        }
        map
    }

    /// Requires `actual` to fit `expected`: equal after inference, or a type
    /// that implements the expected interface.
    fn coerce(&mut self, actual: &Ty, expected: &Ty, span: Span) {
        let (a, x) = (self.infer.zonk(actual), self.infer.zonk(expected));
        if let Ty::Named(xd, _) = &x
            && self.env.is_interface(xd)
            && !matches!(&a, Ty::Named(ad, _) if ad == xd)
            && matches!(&a, Ty::Named(..) | Ty::Param(..))
            && self.env.satisfies(&a, xd)
        {
            if matches!(&a, Ty::Named(ad, _) if [ty::INT, ty::FLOAT, ty::BOOL, ty::STRING].contains(&ad.0.as_str()))
            {
                self.out.coercions.insert(span, a.clone());
            }
            if self.env.uses_self(xd) {
                let name = ty::short_name(xd);
                let message = format!(
                    "`{name}` relates a value to others of its own type (`Self`), so it cannot hold a `{}`",
                    self.show(&a)
                );
                let d = Diagnostic::error(codes::SELF_INTERFACE_VALUE, span, message).with_help(
                    format!("use `{name}` as a bound instead: `fn f<T: {name}>(x: T)`"),
                );
                self.report(d);
            }
            return;
        }
        if !self.infer.unify(&a, &x) {
            let message = format!(
                "mismatched types: expected `{}`, found `{}`",
                self.show(&x),
                self.show(&a)
            );
            self.error(codes::TYPE_MISMATCH, span, message);
        }
    }

    fn finish(mut self) {
        for t in std::mem::take(&mut self.fail_results) {
            if matches!(self.infer.zonk(&t), Ty::Var(_)) {
                self.infer.unify(&t, &Ty::prim(ty::UNIT));
            }
        }
        for (span, t) in std::mem::take(&mut self.types) {
            let t = self.infer.zonk(&t);
            self.out.types.entry(span).or_insert(t);
        }
        for (name, span, t) in std::mem::take(&mut self.inferred_lets) {
            let t = self.infer.zonk(&t);
            if t.has_var() {
                let d = Diagnostic::error(
                    codes::CANNOT_INFER,
                    span,
                    format!("cannot infer the type of `{name}`: so far it is `{t}`"),
                )
                .with_help(format!(
                    "annotate the binding, e.g. `let {name}: List<Int> = ...`; Writ has no type arguments in expressions"
                ));
                self.report(d);
            }
        }
        for (t, iface, span) in std::mem::take(&mut self.obligations) {
            let t = self.infer.zonk(&t);
            if !self.env.satisfies(&t, &iface) {
                let message = format!("`{t}` does not implement `{}`", ty::short_name(&iface));
                let d = Diagnostic::error(codes::UNSATISFIED_BOUND, span, message)
                    .with_help("a generic parameter's bounds must hold for the type it is given; add an `impl`");
                self.report(d);
            }
        }
        for hole in self.holes {
            let expected = self.infer.zonk(&hole.expected);
            let mut candidates: Vec<String> = Vec::new();
            if expected.is_known() {
                for (name, id) in hole.in_scope.iter().rev() {
                    let fits = self
                        .locals
                        .get(id)
                        .is_some_and(|t| self.infer.zonk(t) == expected);
                    if fits && !candidates.contains(name) {
                        candidates.push(name.clone());
                    }
                }
            }
            self.out.holes.push(Hole {
                span: hole.span,
                name: hole.name,
                expected: expected.to_string(),
                candidates,
            });
        }
    }

    // ------------------------------------------------------------ functions

    fn fn_sig(mut self, sig: &FnSig, self_ty: Option<Ty>, body: Option<&Block>) {
        self.self_ty = self_ty.clone();
        for p in &sig.params {
            match p {
                Param::SelfParam(span) | Param::VarSelf(span) => {
                    self.receiver = Some((*span, matches!(p, Param::VarSelf(_))));
                    self.bind("self", *span, self_ty.clone().unwrap_or(Ty::Error))
                }
                Param::Named { name, ty, .. } => {
                    let t = self.env.lower(self.m, ty);
                    self.bind(&name.name, name.span, t);
                }
            }
        }
        let ret = match &sig.ret {
            Some(t) => self.env.lower(self.m, t),
            None => Ty::prim(ty::UNIT),
        };
        for p in &sig.params {
            if let Param::Named { ty, .. } = p {
                self.refinements(ty);
            }
        }
        if let Some(t) = &sig.ret {
            self.refinements(t);
        }
        self.rets.push(ret.clone());
        let bool_ty = Ty::prim(ty::BOOL);
        for e in sig.requires.iter().chain(&sig.ensures) {
            self.check(e, &bool_ty);
        }
        if let Some(d) = &sig.decreases {
            self.check(d, &Ty::prim(ty::INT));
        }
        if let Some(body) = body {
            if ret.is(ty::UNIT) {
                self.block(body, None);
            } else {
                self.block(body, Some(&ret));
            }
        }
        self.finish();
    }

    // ------------------------------------------------------------ refinements

    /// Type checks the refinements inside a type: comparison values and range
    /// bounds have the base type; a predicate is a `Bool` function whose first
    /// parameter is the refined value.
    fn refinements(&mut self, t: &Type) {
        match &t.kind {
            TypeKind::Named { args, .. } => args.iter().for_each(|a| self.refinements(a)),
            TypeKind::Fn { params, ret } => {
                params.iter().for_each(|p| self.refinements(p));
                self.refinements(ret);
            }
            TypeKind::Refined { base, refinement } => {
                self.refinements(base);
                let base_ty = self.env.lower(self.m, base);
                self.refinement(refinement, &base_ty);
            }
            TypeKind::Error => {}
        }
    }

    fn refinement(&mut self, r: &Refinement, base: &Ty) {
        match &r.kind {
            RefinementKind::Compare { op, value } => {
                self.check(value, base);
                if !matches!(op, BinOp::Eq | BinOp::Ne) {
                    self.require_op(base, &[ty::INT, ty::FLOAT, ty::STRING], op.as_str(), r.span);
                }
            }
            RefinementKind::Range { lo, hi } => {
                self.check(lo, base);
                self.check(hi, base);
                self.require_op(base, &[ty::INT, ty::FLOAT], "..", r.span);
            }
            RefinementKind::Predicate { name, args } => self.predicate(name, args, base, r.span),
            RefinementKind::Not(inner) => self.refinement(inner, base),
            RefinementKind::All(items) | RefinementKind::Any(items) => {
                items.iter().for_each(|i| self.refinement(i, base));
            }
        }
    }

    fn predicate(&mut self, name: &Ident, args: &[Arg], base: &Ty, span: Span) {
        let def = self.def_at(name.span);
        let Some(Item::Fn { module, sig }) = def.as_ref().and_then(|d| self.env.items.get(d))
        else {
            if def.is_some() {
                let message = format!(
                    "`{}` is not a predicate: a refinement predicate is a function returning `Bool`",
                    name.name
                );
                self.error(codes::NOT_CALLABLE, name.span, message);
            }
            return;
        };
        let map = self.fresh_map(&self.env.generic_ids(*module, &sig.generics), span);
        let params = self.sig_params(*module, sig, &map);
        let Some((subject, rest)) = params.split_first() else {
            let message = format!(
                "`{}` takes no parameter, so it cannot test the refined value",
                name.name
            );
            self.error(codes::ARITY, name.span, message);
            return;
        };
        if !self.infer.unify(&subject.1, base) {
            let message = format!(
                "predicate `{}` tests a `{}`, but the refined type is `{}`",
                name.name,
                self.show(&subject.1),
                self.show(base)
            );
            self.error(codes::TYPE_MISMATCH, name.span, message);
        }
        let ret = self.sig_ret(*module, sig, &map);
        if !self.infer.unify(&ret, &Ty::prim(ty::BOOL)) {
            let message = format!(
                "predicate `{}` must return `Bool`, not `{}`",
                name.name,
                self.show(&ret)
            );
            self.error(codes::TYPE_MISMATCH, name.span, message);
        }
        self.args(rest, args, span, &name.name);
    }

    // ------------------------------------------------------------ statements

    /// The type of a block: its last expression, `Unit`, or anything when it
    /// ends by leaving (`return`, `break`, `continue`).
    fn block(&mut self, block: &Block, expected: Option<&Ty>) -> Ty {
        self.scoped(|fx| {
            let Some((last, init)) = block.stmts.split_last() else {
                let unit = Ty::prim(ty::UNIT);
                if let Some(x) = expected {
                    fx.coerce(&unit, x, block.span);
                }
                return unit;
            };
            for s in init {
                fx.stmt(s);
            }
            match &last.kind {
                StmtKind::Expr(e) => match expected {
                    Some(x) => {
                        fx.check(e, x);
                        x.clone()
                    }
                    None => fx.infer(e),
                },
                StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue => {
                    fx.stmt(last);
                    fx.infer.fresh()
                }
                _ => {
                    fx.stmt(last);
                    let unit = Ty::prim(ty::UNIT);
                    if let Some(x) = expected {
                        fx.coerce(&unit, x, last.span);
                    }
                    unit
                }
            }
        })
    }

    fn stmt(&mut self, stmt: &Stmt) {
        let bool_ty = Ty::prim(ty::BOOL);
        match &stmt.kind {
            StmtKind::Let {
                name, ty, value, ..
            } => {
                let t = match ty {
                    Some(ty) => {
                        self.refinements(ty);
                        let t = self.env.lower(self.m, ty);
                        self.check(value, &t);
                        t
                    }
                    None => {
                        let t = self.infer(value);
                        if !matches!(value.kind, ExprKind::Hole(_)) {
                            self.inferred_lets
                                .push((name.name.clone(), name.span, t.clone()));
                        }
                        t
                    }
                };
                self.bind(&name.name, name.span, t);
            }
            StmtKind::Assign { target, value } => {
                self.require_mutable(target, None);
                let t = self.infer(target);
                self.check(value, &t);
            }
            StmtKind::Return(value) => {
                let ret = self.rets.last().cloned().unwrap_or(Ty::Error);
                match value {
                    Some(v) => self.check(v, &ret),
                    None => self.coerce(&Ty::prim(ty::UNIT), &ret, stmt.span),
                }
            }
            StmtKind::While {
                cond,
                invariants,
                decreases,
                body,
            } => {
                self.check(cond, &bool_ty);
                invariants.iter().for_each(|i| self.check(i, &bool_ty));
                if let Some(d) = decreases {
                    self.check(d, &Ty::prim(ty::INT));
                }
                self.block(body, None);
            }
            StmtKind::For {
                var,
                iter,
                invariants,
                body,
            } => {
                let it = self.infer(iter);
                let elem = self.element_type(&it, iter.span);
                if let Some(var) = var.as_ref()
                    && self.infer.zonk(&it).is(ty::LIST)
                {
                    self.item_in_invariants(var, invariants);
                }
                self.scoped(|fx| {
                    if let Some(var) = var.as_ref().filter(|v| v.name != "_") {
                        fx.bind(&var.name, var.span, elem);
                    }
                    invariants
                        .iter()
                        .for_each(|i| fx.check(i, &Ty::prim(ty::BOOL)));
                    fx.block(body, None);
                });
            }
            StmtKind::Assert(e) => self.check(e, &bool_ty),
            StmtKind::Expr(e) => {
                let t = self.infer(e);
                self.unused_result(e, &t);
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Note(_) => {}
        }
    }

    /// E0500: in a `for` over a list, the loop variable is an item, which has
    /// no meaning before the first iteration or after the last (D086).
    fn item_in_invariants(&mut self, var: &Ident, invariants: &[Expr]) {
        let id = DefId(lid(var.span));
        let mut uses = Vec::new();
        for inv in invariants {
            inv.walk(&mut |e| {
                if matches!(e.kind, ExprKind::Name(_)) && self.def_at(e.span).as_ref() == Some(&id)
                {
                    uses.push(e.span);
                }
            });
        }
        for span in uses {
            let message = format!(
                "`{}` is an item of the list, so the loop's invariants cannot mention it",
                var.name
            );
            let d = Diagnostic::error(codes::LIST_LOOP_ITEM, span, message).with_help(
                "loop over positions instead, as `for i in 0..items.len()`: there `i` is the next position",
            );
            self.report(d);
        }
    }

    fn element_type(&mut self, it: &Ty, span: Span) -> Ty {
        match self.infer.zonk(it) {
            Ty::Named(d, args) if (d.0 == ty::LIST || d.0 == ty::RANGE) && args.len() == 1 => {
                args[0].clone()
            }
            Ty::Var(_) | Ty::Error => self.infer.fresh(),
            other => {
                let message =
                    format!("cannot iterate over `{other}`: `for` needs a `List` or a range");
                self.error(codes::TYPE_MISMATCH, span, message);
                Ty::Error
            }
        }
    }

    /// Only `var` bindings (and fields reached through them) can be assigned.
    /// `target` must be a place the code may change (D054): a `var` binding or
    /// parameter, a field reached through one, or `self` in a `var self`
    /// method. `why` explains a requirement coming from a call.
    fn require_mutable(&mut self, target: &Expr, why: Option<String>) {
        let mut root = target;
        while let ExprKind::Field { base, .. } = &root.kind {
            root = base;
        }
        let whole = std::ptr::eq(root, target);
        let (name, def) = match &root.kind {
            ExprKind::SelfRef => {
                let Some((span, mutable)) = self.receiver else {
                    return;
                };
                if mutable {
                    return;
                }
                let what = if whole { "`self`" } else { "a field of `self`" };
                let message = match &why {
                    Some(why) => format!(
                        "{why}, so {what} must be changeable: declare the method with `var self`"
                    ),
                    None => {
                        format!("cannot assign to {what}: the method does not declare `var self`")
                    }
                };
                let d = Diagnostic::error(codes::IMMUTABLE, target.span, message)
                    .with_help("a method that changes its receiver says so in its signature")
                    .with_replacement(span, "var self", "declare `var self`");
                self.report(d);
                return;
            }
            ExprKind::Name(name) => match self.def_at(root.span) {
                Some(def) => (name.clone(), def),
                None => return,
            },
            _ => {
                if let Some(why) = why {
                    let message =
                        format!("{why}, so it needs a `var` binding, not a temporary value");
                    let d = Diagnostic::error(codes::IMMUTABLE, target.span, message)
                        .with_help("store the value in a `var` first");
                    self.report(d);
                }
                return;
            }
        };
        let kind = self.env.modules[self.m].local_kinds.get(&def.0).copied();
        if let Some(why) = &why
            && self.captured(&def.0)
        {
            // Plain assignments are reported by the resolver.
            let message = format!(
                "{why}, but `{name}` is captured by this lambda, which gets its own copy: the change is lost outside, and the copy starts afresh at each call"
            );
            let d = Diagnostic::error(codes::CAPTURED_ASSIGNMENT, root.span, message).with_help(
                "return the new value from the lambda instead, or keep the state in a capability (a `Clock`, a `Db` table)",
            );
            self.report(d);
            return;
        }
        if matches!(kind, Some("var" | "var_param")) {
            return;
        }
        let what = if whole {
            format!("`{name}`")
        } else {
            format!("a field of `{name}`")
        };
        let not_var = match kind {
            Some(_) => "it is not declared with `var`",
            None => "it is not a variable",
        };
        let message = match &why {
            Some(why) => format!("{why}, but {what} cannot change: {not_var}"),
            None => format!("cannot assign to {what}: {not_var}"),
        };
        let mut d = Diagnostic::error(codes::IMMUTABLE, target.span, message)
            .with_help("only `var` bindings and parameters (and `self` in a `var self` method) can change; or build a new value with `with`");
        if kind == Some("let")
            && let Some(span) = self.let_keyword(&def)
        {
            d = d.with_replacement(span, "var", "declare it with `var`");
        }
        if kind == Some("param")
            && let Some(at) = def
                .0
                .strip_prefix("local:")
                .and_then(|n| n.parse::<usize>().ok())
        {
            d = d.with_fix(
                "declare the parameter with `var`",
                vec![Edit {
                    span: Span::at(at),
                    replacement: "var ".to_string(),
                }],
            );
        }
        self.report(d);
    }

    /// Span of the `let` keyword before the binding `def` (`local:<offset>`).
    fn let_keyword(&self, def: &DefId) -> Option<Span> {
        let at: usize = def.0.strip_prefix("local:")?.parse().ok()?;
        let before = self.src()[..at].trim_end();
        before
            .ends_with("let")
            .then(|| Span::new(before.len() - 3, before.len()))
    }

    // ------------------------------------------------------------ expressions

    fn check(&mut self, e: &Expr, expected: &Ty) {
        self.check_kind(e, expected);
        self.types.push((e.span, expected.clone()));
    }

    fn check_kind(&mut self, e: &Expr, expected: &Ty) {
        match &e.kind {
            ExprKind::Lambda { params, ret, body } => {
                let t = self.lambda(params, ret.as_ref(), body, Some(expected), e.span);
                self.coerce(&t, expected, e.span);
            }
            ExprKind::Hole(name) => self.hole(e.span, name.clone(), expected.clone()),
            ExprKind::If {
                branches,
                else_block: Some(else_block),
            } => {
                for b in branches {
                    self.check(&b.cond, &Ty::prim(ty::BOOL));
                    self.block(&b.body, Some(expected));
                }
                self.block(else_block, Some(expected));
            }
            ExprKind::Match { scrutinee, arms } => {
                self.match_expr(e, scrutinee, arms, Some(expected));
            }
            ExprKind::List(items) => {
                let elem = match self.infer.zonk(expected) {
                    Ty::Named(d, args) if d.0 == ty::LIST && args.len() == 1 => args[0].clone(),
                    _ => self.infer.fresh(),
                };
                for item in items {
                    self.check(item, &elem);
                }
                self.coerce(&Ty::named(ty::LIST, vec![elem]), expected, e.span);
            }
            _ => {
                let t = self.infer(e);
                if self.body_as_text(e, &t, expected) {
                    return;
                }
                self.coerce(&t, expected, e.span);
            }
        }
    }

    /// `response.body` where text is expected: the body became `Bytes`
    /// (D103), so the fix reads it as text, `response.text()?`.
    fn body_as_text(&mut self, e: &Expr, actual: &Ty, expected: &Ty) -> bool {
        let ExprKind::Field { base, name } = &e.kind else {
            return false;
        };
        let (actual, expected) = (self.infer.zonk(actual), self.infer.zonk(expected));
        let response = self
            .types
            .iter()
            .rev()
            .find(|(s, _)| *s == base.span)
            .is_some_and(|(_, t)| self.infer.zonk(t).is("std.net::Net::Response"));
        if name.name != "body" || !actual.is(ty::BYTES) || !expected.is(ty::STRING) || !response {
            return false;
        }
        let base_text = &self.src()[base.span.lo..base.span.hi];
        let d = Diagnostic::error(
            codes::TYPE_MISMATCH,
            e.span,
            "mismatched types: expected `String`, found `Bytes`: a response body is bytes now",
        )
        .with_help("read it as text with `.text()`, which fails with `Net.Error.NotText`")
        .with_replacement(
            e.span,
            format!("{base_text}.text()?"),
            "read the body as text",
        );
        self.report(d);
        true
    }

    fn hole(&mut self, span: Span, name: Option<String>, expected: Ty) {
        let in_scope = self.frames.iter().flatten().cloned().collect();
        self.holes.push(PendingHole {
            span,
            name,
            expected,
            in_scope,
        });
    }

    fn infer(&mut self, e: &Expr) -> Ty {
        let t = self.infer_kind(e);
        self.types.push((e.span, t.clone()));
        t
    }

    fn infer_kind(&mut self, e: &Expr) -> Ty {
        match &e.kind {
            ExprKind::Lit(Lit::Int(_)) => Ty::prim(ty::INT),
            ExprKind::Lit(Lit::Float(_)) => Ty::prim(ty::FLOAT),
            ExprKind::Lit(Lit::Str(_)) => Ty::prim(ty::STRING),
            ExprKind::Lit(Lit::Bool(_)) => Ty::prim(ty::BOOL),
            ExprKind::Interpolated(parts) => {
                for part in parts {
                    if let StrPart::Expr(e) = part {
                        self.infer(e);
                    }
                }
                Ty::prim(ty::STRING)
            }
            ExprKind::Name(_) => self.name_ty(e.span),
            ExprKind::SelfRef => self.self_ty.clone().unwrap_or(Ty::Error),
            ExprKind::Hole(name) => {
                let t = self.infer.fresh();
                self.hole(e.span, name.clone(), t.clone());
                t
            }
            ExprKind::List(items) => {
                let elem = self.infer.fresh();
                for item in items {
                    self.check(item, &elem);
                }
                Ty::named(ty::LIST, vec![elem])
            }
            ExprKind::Unary { op, operand } => match op {
                UnaryOp::Not => {
                    self.check(operand, &Ty::prim(ty::BOOL));
                    Ty::prim(ty::BOOL)
                }
                UnaryOp::Neg => {
                    let t = self.infer(operand);
                    self.require_op(&t, &[ty::INT, ty::FLOAT], "-", e.span);
                    t
                }
            },
            ExprKind::Binary { op, lhs, rhs } => self.binary(*op, lhs, rhs, e.span),
            ExprKind::Call { callee, args } => self.call(e, callee, args),
            ExprKind::Field { base, name } => self.field(base, name),
            ExprKind::Try(inner) => self.try_op(inner, e.span),
            ExprKind::Record { ctor, fields } => self.record(e, ctor, fields),
            ExprKind::With { base, fields } => self.with(base, fields),
            ExprKind::If {
                branches,
                else_block,
            } => {
                let bool_ty = Ty::prim(ty::BOOL);
                let Some(else_block) = else_block else {
                    for b in branches {
                        self.check(&b.cond, &bool_ty);
                        self.block(&b.body, None);
                    }
                    return Ty::prim(ty::UNIT);
                };
                let mut result: Option<Ty> = None;
                for b in branches {
                    self.check(&b.cond, &bool_ty);
                    let t = self.block(&b.body, result.as_ref());
                    result.get_or_insert(t);
                }
                self.block(else_block, result.as_ref())
            }
            ExprKind::Match { scrutinee, arms } => self.match_expr(e, scrutinee, arms, None),
            ExprKind::Lambda { params, ret, body } => {
                self.lambda(params, ret.as_ref(), body, None, e.span)
            }
            ExprKind::Error => Ty::Error,
        }
    }

    /// The type of a name used as a value.
    fn name_ty(&mut self, span: Span) -> Ty {
        let Some(def) = self.def_at(span) else {
            return Ty::Error;
        };
        if def.0.starts_with("local:") {
            return self.locals.get(&def.0).cloned().unwrap_or(Ty::Error);
        }
        if def.0 == "builtin::result" {
            return self.rets.first().cloned().unwrap_or(Ty::Error);
        }
        match self.env.items.get(&def) {
            Some(Item::Fn { module, sig }) => {
                let map = self.fresh_map(&self.env.generic_ids(*module, &sig.generics), span);
                let params = self
                    .sig_params(*module, sig, &map)
                    .into_iter()
                    .map(|(_, t)| t)
                    .collect();
                Ty::Fn(params, Box::new(self.sig_ret(*module, sig, &map)))
            }
            Some(Item::Const { module, decl }) => self.env.lower(*module, &decl.ty),
            Some(Item::Variant {
                enum_id,
                decl,
                index,
                module,
            }) => {
                let (enum_ty, map) = self.fresh_enum(enum_id);
                match &decl.variants[*index].payload {
                    VariantPayload::Unit => enum_ty,
                    VariantPayload::Positional(p) => {
                        let payload = self.env.lower(*module, p).subst(&map);
                        Ty::Fn(vec![payload], Box::new(enum_ty))
                    }
                    VariantPayload::Fields(_) => {
                        let name = &decl.variants[*index].name.name;
                        self.error(
                            codes::TYPE_MISMATCH,
                            span,
                            format!("`{name}` has named fields: write `{name} {{ ... }}`"),
                        );
                        Ty::Error
                    }
                }
            }
            _ => Ty::Error,
        }
    }

    fn fresh_enum(&mut self, enum_id: &DefId) -> (Ty, HashMap<String, Ty>) {
        let params = self.env.type_params(enum_id);
        let args: Vec<Ty> = params.iter().map(|_| self.infer.fresh()).collect();
        let map = self.env.subst_for(enum_id, &args);
        (Ty::Named(enum_id.clone(), args), map)
    }

    fn sig_params(
        &self,
        module: usize,
        sig: &FnSig,
        map: &HashMap<String, Ty>,
    ) -> Vec<(String, Ty)> {
        sig.params
            .iter()
            .filter_map(|p| match p {
                Param::Named { name, ty, .. } => {
                    Some((name.name.clone(), self.env.lower(module, ty).subst(map)))
                }
                Param::SelfParam(_) | Param::VarSelf(_) => None,
            })
            .collect()
    }

    fn sig_ret(&self, module: usize, sig: &FnSig, map: &HashMap<String, Ty>) -> Ty {
        match &sig.ret {
            Some(t) => self.env.lower(module, t).subst(map),
            None => Ty::prim(ty::UNIT),
        }
    }

    /// `allowed` lists the types an operator takes; `Num` in it admits a
    /// type parameter bound by `Num` (D122).
    fn require_op(&mut self, t: &Ty, allowed: &[&str], op: &str, span: Span) {
        let t = self.infer.zonk(t);
        let num = DefId(ty::NUM.to_string());
        let ok = match &t {
            Ty::Param(..) => allowed.contains(&ty::NUM) && self.env.satisfies(&t, &num),
            Ty::Named(d, _) => d.0 != ty::NUM && allowed.contains(&d.0.as_str()),
            Ty::Var(_) | Ty::Error => true,
            _ => false,
        };
        if !ok {
            let names: Vec<String> = allowed
                .iter()
                .map(|a| match *a {
                    ty::NUM => "a type parameter bound by `Num`".to_string(),
                    a => format!("`{}`", Ty::prim(a)),
                })
                .collect();
            let message = format!(
                "`{op}` is not defined for `{t}`; it works on {}",
                names.join(", ")
            );
            self.error(codes::BAD_OPERAND, span, message);
        }
    }

    fn binary(&mut self, op: BinOp, lhs: &Expr, rhs: &Expr, span: Span) -> Ty {
        let bool_ty = Ty::prim(ty::BOOL);
        match op {
            BinOp::And | BinOp::Or | BinOp::Implies => {
                self.check(lhs, &bool_ty);
                self.check(rhs, &bool_ty);
                bool_ty
            }
            BinOp::Eq | BinOp::Ne => {
                let t = self.infer(lhs);
                self.check(rhs, &t);
                bool_ty
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let t = self.infer(lhs);
                self.check(rhs, &t);
                self.require_op(
                    &t,
                    &[ty::INT, ty::FLOAT, ty::STRING, ty::NUM],
                    op.as_str(),
                    span,
                );
                bool_ty
            }
            BinOp::Range => {
                let int = Ty::prim(ty::INT);
                self.check(lhs, &int);
                self.check(rhs, &int);
                Ty::named(ty::RANGE, vec![int])
            }
            BinOp::Add => {
                let t = self.infer(lhs);
                self.check(rhs, &t);
                self.require_op(&t, &[ty::INT, ty::FLOAT, ty::STRING, ty::NUM], "+", span);
                t
            }
            BinOp::Sub | BinOp::Mul => {
                let t = self.infer(lhs);
                self.check(rhs, &t);
                self.require_op(&t, &[ty::INT, ty::FLOAT, ty::NUM], op.as_str(), span);
                t
            }
            BinOp::Div | BinOp::Rem => {
                let t = self.infer(lhs);
                self.check(rhs, &t);
                self.require_op(&t, &[ty::INT, ty::FLOAT], op.as_str(), span);
                t
            }
        }
    }

    fn lambda(
        &mut self,
        params: &[LambdaParam],
        ret: Option<&Type>,
        body: &Block,
        expected: Option<&Ty>,
        span: Span,
    ) -> Ty {
        let (mut expected_params, mut expected_ret) = (None, None);
        if let Some(Ty::Fn(ps, r)) = expected.map(|x| self.infer.zonk(x)) {
            if ps.len() == params.len() {
                expected_params = Some(ps);
                expected_ret = Some(*r);
            } else {
                let message = format!(
                    "this function takes {} parameter(s), but {} are expected",
                    params.len(),
                    ps.len()
                );
                self.error(codes::ARITY, span, message);
            }
        }
        self.scoped(|fx| {
            fx.lambda_frames.push(fx.frames.len() - 1);
            let mut tys = Vec::new();
            for (i, p) in params.iter().enumerate() {
                let t = match (&p.ty, &expected_params) {
                    (Some(ty), _) => {
                        fx.refinements(ty);
                        fx.env.lower(fx.m, ty)
                    }
                    (None, Some(ps)) => ps[i].clone(),
                    (None, None) => fx.infer.fresh(),
                };
                if let (Some(_), Some(ps)) = (&p.ty, &expected_params) {
                    fx.coerce(&t, &ps[i], p.name.span);
                }
                fx.bind(&p.name.name, p.name.span, t.clone());
                tys.push(t);
            }
            let r = match (ret, expected_ret) {
                (Some(t), _) => fx.env.lower(fx.m, t),
                (None, Some(r)) => r,
                (None, None) => fx.infer.fresh(),
            };
            fx.rets.push(r.clone());
            fx.block(body, Some(&r));
            fx.rets.pop();
            fx.lambda_frames.pop();
            Ty::Fn(tys, Box::new(r))
        })
    }

    // ------------------------------------------------------------ calls

    fn call(&mut self, e: &Expr, callee: &Expr, args: &[Arg]) -> Ty {
        let target_span = match &callee.kind {
            ExprKind::Name(_) => Some(callee.span),
            ExprKind::Field { name, .. } => Some(name.span),
            _ => None,
        };
        if let Some(def) = target_span.and_then(|s| self.def_at(s)) {
            if def.0 == "builtin::old" {
                return match args {
                    [arg] => self.infer(&arg.value),
                    _ => {
                        self.error(codes::ARITY, e.span, "`old` takes one argument".to_string());
                        Ty::Error
                    }
                };
            }
            if let Some(Item::Fn { module, sig }) = self.env.items.get(&def) {
                if def.0 != "std.prelude::fail" && self.pure_sig(*module, sig) {
                    self.pure_calls.insert(e.span);
                }
                let map = self.fresh_map(&self.env.generic_ids(*module, &sig.generics), e.span);
                let params = self.sig_params(*module, sig, &map);
                self.args(&params, args, e.span, &sig.name.name);
                self.var_args(sig, &params, args);
                let ret = self.sig_ret(*module, sig, &map);
                if def.0 == "std.prelude::fail" {
                    self.fail_results.push(ret.clone());
                }
                return ret;
            }
        }
        if let ExprKind::Field { base, name } = &callee.kind
            && self.def_at(name.span).is_none()
        {
            return match self.type_def_of(base) {
                Some(def) => self.static_call(&def, name, args, e.span),
                None => self.method_call(base, name, args, e.span),
            };
        }
        let callee_ty = self.infer(callee);
        match self.infer.zonk(&callee_ty) {
            Ty::Fn(params, ret) => {
                let params: Vec<(String, Ty)> =
                    params.into_iter().map(|t| (String::new(), t)).collect();
                self.args(&params, args, e.span, "this function");
                *ret
            }
            Ty::Error | Ty::Var(_) => {
                args.iter().for_each(|a| {
                    self.infer(&a.value);
                });
                Ty::Error
            }
            other => {
                self.error(
                    codes::NOT_CALLABLE,
                    callee.span,
                    format!("`{other}` is not a function"),
                );
                Ty::Error
            }
        }
    }

    /// The type item a path names, when the path is a type (`Map` in `Map.empty()`).
    fn type_def_of(&self, e: &Expr) -> Option<DefId> {
        let span = match &e.kind {
            ExprKind::Name(_) => e.span,
            ExprKind::Field { name, .. } => name.span,
            _ => return None,
        };
        let def = self.def_at(span)?;
        match self.env.items.get(&def)? {
            Item::Alias { module, decl } => match self.env.lower(*module, &decl.ty) {
                Ty::Named(d, _) => Some(d),
                _ => None,
            },
            Item::Record { .. }
            | Item::Enum { .. }
            | Item::Extern { .. }
            | Item::Interface { .. } => Some(def),
            _ => None,
        }
    }

    fn static_call(&mut self, def: &DefId, name: &Ident, args: &[Arg], span: Span) -> Ty {
        let methods = self.env.methods(def);
        let Some(method) = methods.iter().find(|m| m.sig.name.name == name.name) else {
            let candidates: Vec<&str> = methods.iter().map(|m| m.sig.name.name.as_str()).collect();
            self.no_method(&Ty::Named(def.clone(), Vec::new()), name, &candidates);
            args.iter().for_each(|a| {
                self.infer(&a.value);
            });
            return Ty::Error;
        };
        if method.sig.params.iter().any(Param::is_self) {
            let message = format!(
                "`{}` is a method: call it on a value, as `value.{}(...)`",
                name.name, name.name
            );
            self.error(codes::NO_METHOD, name.span, message);
            return Ty::Error;
        }
        let target = DefId(format!("{}::{}", def.0, name.name));
        self.out.method_refs.push((name.span, target));
        let (map, _) = self.instantiate(method, span);
        let params = self.sig_params(method.module, method.sig, &map);
        self.args(&params, args, span, &name.name);
        self.var_args(method.sig, &params, args);
        self.sig_ret(method.module, method.sig, &map)
    }

    fn instantiate(&mut self, method: &MethodRef, span: Span) -> (HashMap<String, Ty>, Ty) {
        let mut ids = method.owner_generics.clone();
        ids.extend(self.env.generic_ids(method.module, &method.sig.generics));
        let map = self.fresh_map(&ids, span);
        let owner = method.owner_ty.subst(&map);
        (map, owner)
    }

    fn method_call(&mut self, base: &Expr, name: &Ident, args: &[Arg], span: Span) -> Ty {
        let recv = self.infer(base);
        let recv = self.infer.zonk(&recv);
        let bound_receiver = matches!(recv, Ty::Param(..));
        let methods = match &recv {
            Ty::Named(def, _) => self.env.methods(def),
            Ty::Param(id, _) => self
                .env
                .bounds
                .get(id)
                .into_iter()
                .flatten()
                .flat_map(|iface| self.env.methods(iface))
                .collect(),
            _ => {
                args.iter().for_each(|a| {
                    self.infer(&a.value);
                });
                return Ty::Error;
            }
        };
        let Some(method) = methods.iter().find(|m| m.sig.name.name == name.name) else {
            if let Some(Ty::Fn(params, ret)) = self.field_ty(&recv, &name.name) {
                let params: Vec<(String, Ty)> =
                    params.into_iter().map(|t| (String::new(), t)).collect();
                self.args(&params, args, span, &name.name);
                return *ret;
            }
            let candidates: Vec<&str> = methods.iter().map(|m| m.sig.name.name.as_str()).collect();
            self.no_method(&recv, name, &candidates);
            args.iter().for_each(|a| {
                self.infer(&a.value);
            });
            return Ty::Error;
        };
        if let Ty::Named(def, _) = &recv {
            let target = DefId(format!("{}::{}", def.0, name.name));
            if TEST_ONLY_METHODS.contains(&target.0.as_str()) && !self.in_test {
                let message = format!("`{}` is only for tests", name.name);
                let d = Diagnostic::error(codes::TEST_ONLY, name.span, message).with_help(
                    "stub responses in a `test` block; code under test calls `get` or `post`",
                );
                self.report(d);
            }
            self.out.method_refs.push((name.span, target));
        }
        if !super::caps::is_capability(self.env, &recv) && self.pure_sig(method.module, method.sig)
        {
            self.pure_calls.insert(span);
        }
        let (mut map, owner) = self.instantiate(method, span);
        if !bound_receiver {
            self.coerce(&recv, &owner, base.span);
        }
        if let Some(id) = &method.self_param {
            map.insert(id.clone(), recv.clone());
        }
        if let Some(iface) = &method.derived {
            self.obligations
                .push((recv.clone(), iface.clone(), base.span));
        }
        if method
            .sig
            .params
            .iter()
            .any(|p| matches!(p, Param::VarSelf(_)))
        {
            let why = format!("`{}` changes its receiver (`var self`)", name.name);
            self.require_mutable(base, Some(why));
        }
        let params = self.sig_params(method.module, method.sig, &map);
        self.args(&params, args, span, &name.name);
        self.var_args(method.sig, &params, args);
        self.sig_ret(method.module, method.sig, &map)
    }

    /// An argument for a `var` parameter must be a place the caller can change.
    fn var_args(&mut self, sig: &FnSig, params: &[(String, Ty)], args: &[Arg]) {
        let named: Vec<(&str, bool)> = sig
            .params
            .iter()
            .filter_map(|p| match p {
                Param::Named { name, mutable, .. } => Some((name.name.as_str(), *mutable)),
                _ => None,
            })
            .collect();
        for (i, arg) in args.iter().enumerate() {
            let param = match &arg.label {
                Some(label) => named.iter().find(|(n, _)| *n == label.name),
                None => named.get(i),
            };
            if let Some((name, true)) = param {
                let why = format!(
                    "`{}` changes its argument `{name}` (`var {name}`)",
                    sig.name.name
                );
                self.require_mutable(&arg.value, Some(why));
                if let Some((_, expected)) = params.iter().find(|(n, _)| n == name) {
                    self.exact_var_type(&arg.value, expected, &sig.name.name, name);
                }
            }
        }
    }

    /// D068: a `var` argument has exactly the parameter's type, so the value
    /// written back always fits the caller's binding. The fix annotates the binding.
    fn exact_var_type(&mut self, arg: &Expr, expected: &Ty, callee: &str, param: &str) {
        let ExprKind::Name(name) = &arg.kind else {
            return;
        };
        let Some(def) = self.def_at(arg.span) else {
            return;
        };
        let Some(actual) = self.locals.get(&def.0) else {
            return;
        };
        let (actual, expected) = (self.infer.zonk(actual), self.infer.zonk(expected));
        if actual == expected || !actual.is_known() || !expected.is_known() {
            return;
        }
        let mut d = Diagnostic::error(
            codes::TYPE_MISMATCH,
            arg.span,
            format!(
                "`{callee}` writes a `{expected}` back into `{name}`, which is a `{actual}`: a `var` argument must have exactly the parameter's type (`var {param}: {expected}`)"
            ),
        )
        .with_help(format!("declare the binding with the parameter's type: `var {name}: {expected} = ...`"));
        if let Some(at) = self.unannotated_binding_end(&def) {
            d = d.with_fix(
                format!("annotate `{name}` as `{expected}`"),
                vec![Edit {
                    span: Span::at(at),
                    replacement: format!(": {expected}"),
                }],
            );
        }
        self.report(d);
    }

    /// End of a binding's name (`local:<offset>`) when no `: Type` follows it.
    fn unannotated_binding_end(&self, def: &DefId) -> Option<usize> {
        let at: usize = def.0.strip_prefix("local:")?.parse().ok()?;
        let src = self.src();
        let len = src[at..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
        let end = at + len;
        (!src[end..].trim_start().starts_with(':')).then_some(end)
    }

    fn no_method(&mut self, recv: &Ty, name: &Ident, candidates: &[&str]) {
        let suggestion = closest(&name.name, candidates.iter().copied());
        let mut d = Diagnostic::error(
            codes::NO_METHOD,
            name.span,
            format!("no method `{}` on `{}`", name.name, self.show(recv)),
        );
        d = match suggestion {
            Some(s) => d
                .with_help(format!("did you mean `{s}`?"))
                .with_replacement(name.span, s, format!("replace with `{s}`")),
            None if candidates.is_empty() => d.with_help("this type has no methods"),
            None => d.with_help(format!("its methods are: {}", candidates.join(", "))),
        };
        self.report(d);
    }

    /// Matches arguments to parameters by label, checks their types, and
    /// reports missing, unknown and extra arguments. Lambdas are checked last
    /// so that the other arguments fix their parameter types first.
    fn args(&mut self, params: &[(String, Ty)], args: &[Arg], call_span: Span, callee: &str) {
        let positional = params.iter().all(|(n, _)| n.is_empty());
        let mut slots: Vec<Option<usize>> = vec![None; args.len()];
        let mut used = vec![false; params.len()];
        for (i, arg) in args.iter().enumerate() {
            let index = match &arg.label {
                Some(label) if !positional => {
                    match params.iter().position(|(n, _)| *n == label.name) {
                        Some(p) if used[p] => {
                            let message = format!("argument `{}` is given twice", label.name);
                            self.error(codes::ARG_LABEL, label.span, message);
                            None
                        }
                        Some(p) => Some(p),
                        // A misspelled label counts for the parameter its fix renames it to.
                        None => self.unknown_label(params, &used, label, callee),
                    }
                }
                _ => used.iter().position(|u| !u),
            };
            if let Some(p) = index {
                used[p] = true;
            } else if arg.label.is_none() || positional {
                let message = format!("too many arguments: `{callee}` takes {}", params.len());
                self.error(codes::ARITY, arg.value.span, message);
            }
            slots[i] = index;
        }
        for lambdas in [false, true] {
            for (arg, slot) in args.iter().zip(&slots) {
                if matches!(arg.value.kind, ExprKind::Lambda { .. }) != lambdas {
                    continue;
                }
                match slot {
                    Some(p) => self.check(&arg.value, &params[*p].1),
                    None => {
                        self.infer(&arg.value);
                    }
                }
            }
        }
        let missing: Vec<&(String, Ty)> = params
            .iter()
            .zip(&used)
            .filter(|(_, u)| !**u)
            .map(|(p, _)| p)
            .collect();
        if !missing.is_empty() {
            self.missing_args(&missing, args, call_span, callee, positional);
        }
    }

    /// Reports an unknown label; returns the parameter it was probably meant for.
    fn unknown_label(
        &mut self,
        params: &[(String, Ty)],
        used: &[bool],
        label: &Ident,
        callee: &str,
    ) -> Option<usize> {
        let free: Vec<&str> = params
            .iter()
            .zip(used)
            .filter(|(_, u)| !**u)
            .map(|((n, _), _)| n.as_str())
            .collect();
        let suggestion = closest(&label.name, free.iter().copied());
        let d = Diagnostic::error(
            codes::ARG_LABEL,
            label.span,
            format!("`{callee}` has no parameter named `{}`", label.name),
        );
        let all: Vec<&str> = params.iter().map(|(n, _)| n.as_str()).collect();
        let d = match suggestion {
            Some(s) => d
                .with_help(format!("did you mean `{s}`?"))
                .with_replacement(label.span, s, format!("replace with `{s}`")),
            None => d.with_help(format!("its parameters are: {}", all.join(", "))),
        };
        self.report(d);
        suggestion.and_then(|s| params.iter().position(|(n, _)| n == s))
    }

    /// Reports missing arguments, with a fix that adds them as typed holes.
    fn missing_args(
        &mut self,
        missing: &[&(String, Ty)],
        args: &[Arg],
        call: Span,
        callee: &str,
        positional: bool,
    ) {
        let names: Vec<String> = missing
            .iter()
            .map(|(n, t)| {
                if n.is_empty() {
                    format!("`{}`", self.show(t))
                } else {
                    format!("`{n}: {}`", self.show(t))
                }
            })
            .collect();
        let mut d = Diagnostic::error(
            codes::ARITY,
            call,
            format!("`{callee}` is missing {}", names.join(", ")),
        )
        .with_help("pass every argument; `?` leaves a typed hole to fill in later");
        if !positional {
            let holes: Vec<String> = missing.iter().map(|(n, _)| format!("{n}: ?")).collect();
            let text = if args.is_empty() {
                holes.join(", ")
            } else {
                format!(", {}", holes.join(", "))
            };
            let at = args
                .last()
                .map_or(call.hi.saturating_sub(1), |a| a.value.span.hi);
            d = d.with_fix(
                "add the missing arguments as holes",
                vec![Edit {
                    span: Span::at(at),
                    replacement: text,
                }],
            );
        }
        self.report(d);
    }

    // ------------------------------------------------------------ fields, records, `?`

    /// Type of field `name` of a record type, if it has one.
    fn field_ty(&self, recv: &Ty, name: &str) -> Option<Ty> {
        let Ty::Named(def, args) = recv else {
            return None;
        };
        let fields = self.env.fields(def)?;
        let map = self.env.subst_for(def, args);
        fields
            .into_iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| t.subst(&map))
    }

    fn field(&mut self, base: &Expr, name: &Ident) -> Ty {
        if self.def_at(name.span).is_some() {
            return self.name_ty(name.span);
        }
        if self.type_def_of(base).is_some() {
            return Ty::Error;
        }
        let recv = self.infer(base);
        let recv = self.infer.zonk(&recv);
        let Ty::Named(def, _) = &recv else {
            return Ty::Error;
        };
        if let Some(t) = self.field_ty(&recv, &name.name) {
            let target = DefId(format!("{}::{}", def.0, name.name));
            self.out.method_refs.push((name.span, target));
            return t;
        }
        let is_method = self
            .env
            .methods(def)
            .iter()
            .any(|m| m.sig.name.name == name.name);
        let fields: Vec<String> = self
            .env
            .fields(def)
            .unwrap_or_default()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        let mut d = Diagnostic::error(
            codes::UNKNOWN_FIELD,
            name.span,
            format!("`{}` has no field `{}`", self.show(&recv), name.name),
        );
        if is_method {
            d = d
                .with_help(format!("`{}` is a method: call it", name.name))
                .with_fix(
                    "add `()`",
                    vec![Edit {
                        span: Span::at(name.span.hi),
                        replacement: "()".to_string(),
                    }],
                );
        } else {
            let suggestion = closest(&name.name, fields.iter().map(String::as_str));
            d = match suggestion {
                Some(s) => d
                    .with_help(format!("did you mean `{s}`?"))
                    .with_replacement(name.span, s, format!("replace with `{s}`")),
                None if fields.is_empty() => d.with_help("this type has no fields"),
                None => d.with_help(format!("its fields are: {}", fields.join(", "))),
            };
        }
        self.report(d);
        Ty::Error
    }

    /// `Account { ... }` or `Variant { ... }`: every field is required.
    fn record(&mut self, e: &Expr, ctor: &Expr, fields: &[FieldInit]) -> Ty {
        let span = match &ctor.kind {
            ExprKind::Field { name, .. } => name.span,
            _ => ctor.span,
        };
        let def = self.def_at(span);
        let (result, map) = match def.as_ref().and_then(|d| self.env.items.get(d)) {
            Some(Item::Record { .. }) => {
                let def = def.clone().expect("checked");
                let args: Vec<Ty> = self
                    .env
                    .type_params(&def)
                    .iter()
                    .map(|_| self.infer.fresh())
                    .collect();
                let map = self.env.subst_for(&def, &args);
                (Ty::Named(def, args), map)
            }
            Some(Item::Variant { enum_id, .. }) => {
                let enum_id = enum_id.clone();
                self.fresh_enum(&enum_id)
            }
            _ => {
                fields.iter().for_each(|f| {
                    self.infer(&f.value);
                });
                return Ty::Error;
            }
        };
        let declared = def
            .as_ref()
            .and_then(|d| self.env.fields(d))
            .unwrap_or_default();
        for f in fields {
            match declared.iter().find(|(n, _)| *n == f.name.name) {
                Some((_, t)) => {
                    let t = t.subst(&map);
                    self.check(&f.value, &t);
                }
                None => {
                    self.infer(&f.value);
                }
            }
        }
        let missing: Vec<&String> = declared
            .iter()
            .map(|(n, _)| n)
            .filter(|n| !fields.iter().any(|f| f.name.name == **n))
            .collect();
        if !missing.is_empty() {
            self.missing_fields(e, ctor, fields, &missing);
        }
        result
    }

    fn missing_fields(&mut self, e: &Expr, ctor: &Expr, fields: &[FieldInit], missing: &[&String]) {
        let list: Vec<String> = missing.iter().map(|n| format!("`{n}`")).collect();
        let holes: Vec<String> = missing.iter().map(|n| format!("{n}: ?")).collect();
        let edit = match fields.last() {
            Some(last) => Edit {
                span: Span::at(last.value.span.hi.max(last.name.span.hi)),
                replacement: format!(", {}", holes.join(", ")),
            },
            None => Edit {
                span: Span::new(ctor.span.hi, e.span.hi),
                replacement: format!(" {{ {} }}", holes.join(", ")),
            },
        };
        let d = Diagnostic::error(
            codes::MISSING_FIELDS,
            e.span,
            format!("missing field(s) {}", list.join(", ")),
        )
        .with_help("a record literal sets every field; `?` leaves a typed hole to fill in later")
        .with_fix("add the missing fields as holes", vec![edit]);
        self.report(d);
    }

    /// `value with { field: new }`: only existing fields can be replaced.
    fn with(&mut self, base: &Expr, fields: &[FieldInit]) -> Ty {
        let t = self.infer(base);
        let t = self.infer.zonk(&t);
        let declared = match &t {
            Ty::Named(def, _) => self.env.fields(def),
            _ => None,
        };
        let Some(declared) = declared else {
            if !matches!(t, Ty::Var(_) | Ty::Error) {
                let message = format!("`with` needs a record, found `{t}`");
                self.error(codes::TYPE_MISMATCH, base.span, message);
            }
            fields.iter().for_each(|f| {
                self.infer(&f.value);
            });
            return t;
        };
        for f in fields {
            match self.field_ty(&t, &f.name.name) {
                Some(ft) => self.check(&f.value, &ft),
                None => {
                    let names: Vec<&str> = declared.iter().map(|(n, _)| n.as_str()).collect();
                    let suggestion = closest(&f.name.name, names.iter().copied());
                    let d = Diagnostic::error(
                        codes::UNKNOWN_FIELD,
                        f.name.span,
                        format!("`{t}` has no field `{}`", f.name.name),
                    );
                    let d = match suggestion {
                        Some(s) => d
                            .with_help(format!("did you mean `{s}`?"))
                            .with_replacement(f.name.span, s, format!("replace with `{s}`")),
                        None => d.with_help(format!("its fields are: {}", names.join(", "))),
                    };
                    self.report(d);
                    self.infer(&f.value);
                }
            }
        }
        t
    }

    /// `e?`: unwraps a `Result` or `Option`, propagating the failure. The
    /// enclosing function must return the same kind with the same error type.
    fn try_op(&mut self, inner: &Expr, span: Span) -> Ty {
        let t = self.infer(inner);
        let t = self.infer.zonk(&t);
        let ret = self.rets.last().cloned().unwrap_or(Ty::Error);
        let ret = self.infer.zonk(&ret);
        let (kind, value) = match &t {
            Ty::Named(d, args) if d.0 == ty::RESULT && args.len() == 2 => {
                (ty::RESULT, args[0].clone())
            }
            Ty::Named(d, args) if d.0 == ty::OPTION && args.len() == 1 => {
                (ty::OPTION, args[0].clone())
            }
            Ty::Var(_) | Ty::Error => return Ty::Error,
            other => {
                let message = format!("`?` applies to a `Result` or an `Option`, found `{other}`");
                self.error(codes::BAD_TRY, span, message);
                return Ty::Error;
            }
        };
        match &ret {
            Ty::Named(d, rargs) if d.0 == kind => {
                if kind == ty::RESULT && rargs.len() == 2 {
                    let Ty::Named(_, args) = &t else {
                        unreachable!()
                    };
                    if !self.infer.unify(&args[1], &rargs[1]) {
                        let message = format!(
                            "`?` cannot propagate an error of type `{}` from a function whose error type is `{}`",
                            self.show(&args[1]),
                            self.show(&rargs[1])
                        );
                        self.error(codes::BAD_TRY, span, message);
                    }
                }
            }
            Ty::Error | Ty::Var(_) => {}
            other => {
                let what = if kind == ty::RESULT {
                    "a `Result`"
                } else {
                    "an `Option`"
                };
                let message = format!(
                    "`?` needs the enclosing function to return {what}, but it returns `{other}`"
                );
                self.error(codes::BAD_TRY, span, message);
            }
        }
        value
    }

    // ------------------------------------------------------------ match and patterns

    fn match_expr(
        &mut self,
        e: &Expr,
        scrutinee: &Expr,
        arms: &[MatchArm],
        expected: Option<&Ty>,
    ) -> Ty {
        let st = self.infer(scrutinee);
        let mut result: Option<Ty> = expected.cloned();
        for arm in arms {
            self.scoped(|fx| {
                fx.pattern(&arm.pattern, &st);
                if let Some(guard) = &arm.guard {
                    fx.check(guard, &Ty::prim(ty::BOOL));
                }
                let t = fx.block(&arm.body, result.as_ref());
                result.get_or_insert(t);
            });
        }
        let st = self.infer.zonk(&st);
        for d in exhaust::check(self.env, self.m, &st, arms, e.span) {
            self.report(d);
        }
        result.unwrap_or(Ty::Error)
    }

    fn pattern(&mut self, p: &Pattern, t: &Ty) {
        match &p.kind {
            PatternKind::Wildcard | PatternKind::Error => {}
            PatternKind::Binding(name) => self.bind(name, p.span, t.clone()),
            PatternKind::Lit { lit, .. } => {
                let lt = match lit {
                    Lit::Int(_) => ty::INT,
                    Lit::Float(_) => ty::FLOAT,
                    Lit::Str(_) => ty::STRING,
                    Lit::Bool(_) => ty::BOOL,
                };
                self.pattern_type(&Ty::prim(lt), t, p.span);
            }
            PatternKind::Ctor { path, payload } => {
                let Some(def) = path.last().and_then(|i| self.def_at(i.span)) else {
                    return;
                };
                let (ctor_ty, map) = match self.env.items.get(&def) {
                    Some(Item::Variant { enum_id, .. }) => {
                        let enum_id = enum_id.clone();
                        self.fresh_enum(&enum_id)
                    }
                    Some(Item::Record { .. }) => {
                        let args: Vec<Ty> = self
                            .env
                            .type_params(&def)
                            .iter()
                            .map(|_| self.infer.fresh())
                            .collect();
                        let map = self.env.subst_for(&def, &args);
                        (Ty::Named(def.clone(), args), map)
                    }
                    _ => return,
                };
                self.pattern_type(&ctor_ty, t, p.span);
                self.payload(&def, payload, &map, p.span);
            }
        }
    }

    fn pattern_type(&mut self, pattern_ty: &Ty, scrutinee: &Ty, span: Span) {
        if !self.infer.unify(pattern_ty, scrutinee) {
            let message = format!(
                "this pattern matches `{}`, but the value is a `{}`",
                self.show(pattern_ty),
                self.show(scrutinee)
            );
            self.error(codes::TYPE_MISMATCH, span, message);
        }
    }

    fn payload(
        &mut self,
        def: &DefId,
        payload: &CtorPayload,
        map: &HashMap<String, Ty>,
        span: Span,
    ) {
        match payload {
            CtorPayload::None => {}
            CtorPayload::Positional(inner) => {
                let payload_ty = match self.env.items.get(def) {
                    Some(Item::Variant {
                        module,
                        decl,
                        index,
                        ..
                    }) => match &decl.variants[*index].payload {
                        VariantPayload::Positional(t) => {
                            Some(self.env.lower(*module, t).subst(map))
                        }
                        _ => None,
                    },
                    _ => None,
                };
                match payload_ty {
                    Some(pt) => self.pattern(inner, &pt),
                    None => {
                        let message = "this constructor has no positional value".to_string();
                        self.error(codes::TYPE_MISMATCH, inner.span, message);
                    }
                }
            }
            CtorPayload::Fields { fields, rest } => {
                let declared = self.env.fields(def).unwrap_or_default();
                for f in fields {
                    let ft = declared
                        .iter()
                        .find(|(n, _)| *n == f.name.name)
                        .map_or(Ty::Error, |(_, t)| t.subst(map));
                    self.pattern(&f.pattern, &ft);
                }
                let missing: Vec<&String> = declared
                    .iter()
                    .map(|(n, _)| n)
                    .filter(|n| !fields.iter().any(|f| f.name.name == **n))
                    .collect();
                if !rest && !missing.is_empty() {
                    let list: Vec<String> = missing.iter().map(|n| format!("`{n}`")).collect();
                    let mut d = Diagnostic::error(
                        codes::MISSING_FIELDS,
                        span,
                        format!("pattern does not mention {}", list.join(", ")),
                    )
                    .with_help("list every field, or write `..` to ignore the rest");
                    if let Some(last) = fields.last() {
                        d = d.with_fix(
                            "ignore the other fields with `..`",
                            vec![Edit {
                                span: Span::at(last.pattern.span.hi.max(last.name.span.hi)),
                                replacement: ", ..".to_string(),
                            }],
                        );
                    }
                    self.report(d);
                }
            }
        }
    }
}

/// An `impl Interface for Type` defines exactly the interface's methods.
/// Checks a field's attributes: only `@data(name: "<text>")` exists so far (D125).
fn attributes(attrs: &[Attribute], field: &str, fcx: &mut Fcx) {
    let mut seen = false;
    for a in attrs {
        if a.name.name != "data" {
            let message = format!("`@{}` is not an attribute", a.name.name);
            let d = Diagnostic::error(codes::BAD_ATTRIBUTE, a.name.span, message)
                .with_help(
                    "the only attribute is `@data(name: \"...\")`, the field's name in documents",
                )
                .with_replacement(a.span, "", "remove the attribute");
            fcx.report(d);
            continue;
        }
        if seen {
            let d = Diagnostic::error(codes::BAD_ATTRIBUTE, a.span, "a field has one `@data`")
                .with_replacement(a.span, "", "remove this `@data`");
            fcx.report(d);
        }
        seen = true;
        for arg in &a.args {
            let ok = arg.label.name == "name" && matches!(&arg.value, Lit::Str(s) if !s.is_empty());
            if !ok {
                let message = format!(
                    "`@data` takes `name: \"...\"`, a non-empty name for `{field}` in documents"
                );
                let d = Diagnostic::error(codes::BAD_ATTRIBUTE, arg.span, message);
                fcx.report(d);
            }
        }
    }
}

fn check_impl_completeness(env: &Env, m: usize, imp: &ImplDecl, diags: &mut Vec<Diagnostic>) {
    let Some(iface_ty) = &imp.interface else {
        return;
    };
    let Some(iface_def) = env.head_def(m, iface_ty) else {
        return;
    };
    let Some(Item::Interface { decl, .. }) = env.items.get(&iface_def) else {
        let message = "only an interface can be implemented `for` a type".to_string();
        diags.push(Diagnostic::error(
            codes::TYPE_MISMATCH,
            iface_ty.span,
            message,
        ));
        return;
    };
    for method in &imp.methods {
        let name = &method.decl.sig.name;
        match decl.methods.iter().find(|s| s.name.name == name.name) {
            None => {
                let message = format!(
                    "`{}` is not a method of interface `{}`",
                    name.name, decl.name.name
                );
                let d = Diagnostic::error(codes::EXTRA_METHOD, name.span, message)
                    .with_help("move it to a separate `impl` block without an interface");
                diags.push(d);
            }
            Some(sig) if sig.params.len() != method.decl.sig.params.len() => {
                let message = format!(
                    "`{}` takes {} parameter(s) in interface `{}`, but {} here",
                    name.name,
                    sig.params.len(),
                    decl.name.name,
                    method.decl.sig.params.len()
                );
                diags.push(Diagnostic::error(codes::ARITY, name.span, message));
            }
            Some(_) => {}
        }
    }
    let missing: Vec<&FnSig> = decl
        .methods
        .iter()
        .filter(|s| {
            !imp.methods
                .iter()
                .any(|m| m.decl.sig.name.name == s.name.name)
        })
        .collect();
    if missing.is_empty() {
        return;
    }
    let names: Vec<String> = missing
        .iter()
        .map(|s| format!("`{}`", s.name.name))
        .collect();
    let mut d = Diagnostic::error(
        codes::MISSING_METHODS,
        iface_ty.span,
        format!(
            "missing method(s) of `{}`: {}",
            decl.name.name,
            names.join(", ")
        ),
    )
    .with_help("an `impl` of an interface defines every method of the interface");
    if let Some(edit) = method_stubs(env.modules[m].src, imp, &missing) {
        d = d.with_fix("add the missing methods with `?` bodies", vec![edit]);
    }
    diags.push(d);
}

/// Inserts `fn ... do ? end name` stubs before the impl's `end impl` line.
fn method_stubs(src: &str, imp: &ImplDecl, missing: &[&FnSig]) -> Option<Edit> {
    let end_span = imp
        .methods
        .last()
        .map(|m| m.decl.body.span)
        .unwrap_or(imp.target.span);
    let after = &src[end_span.hi..];
    let end_at = end_span.hi + after.find("end impl")?;
    let line_start = src[..end_at].rfind('\n').map_or(0, |i| i + 1);
    let indent = format!("{}    ", &src[line_start..end_at]);
    let mut text = String::new();
    for sig in missing {
        if !text.is_empty() || !imp.methods.is_empty() {
            text.push('\n');
        }
        let bare = FnSig {
            requires: Vec::new(),
            ensures: Vec::new(),
            decreases: None,
            intent: None,
            ..(*sig).clone()
        };
        for line in format_fn_sig(&bare).lines() {
            text.push_str(&format!("{indent}{line}\n"));
        }
        text.push_str(&format!(
            "{indent}do\n{indent}    ?\n{indent}end {}\n",
            sig.name.name
        ));
    }
    Some(Edit {
        span: Span::at(line_start),
        replacement: text,
    })
}
