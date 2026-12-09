//! Lowering from the checked AST to Writ IR. It mirrors the interpreter: the
//! same checks, in the same order, with the same messages and locations, so a
//! compiled program fails exactly where `writ test` does. What the backend
//! cannot compile yet is reported as `Unsupported`, never guessed.

use super::ir::{Func, Local, Op, Operand, Part, Program, Rvalue, Site, Stmt, Ty};
use crate::ast::*;
use crate::resolve::DefId;
use crate::span::{LineIndex, Span};
use crate::types::env::{Env, Item};
use crate::types::ty::Ty as CheckedTy;
use std::collections::{HashMap, HashSet};

/// A construct the backend cannot compile yet.
#[derive(Clone, Debug, PartialEq)]
pub struct Unsupported {
    pub module: usize,
    pub span: Span,
    pub what: String,
}

type R<T> = Result<T, Unsupported>;

/// What an executable can start from.
pub(crate) enum EntryPoint<'a> {
    /// A function without parameters: `main`.
    Fn(DefId),
    Test {
        module: usize,
        decl: &'a TestDecl,
    },
}

pub(crate) struct Lowering<'e, 'a> {
    env: &'e Env<'a>,
    /// Obligations proved statically: their checks are not compiled.
    proven: &'e HashSet<(usize, Span)>,
    paths: &'e [String],
    lines: HashMap<usize, LineIndex<'a>>,
    funcs: Vec<Option<Func>>,
    calls: Vec<HashSet<usize>>,
    by_def: HashMap<DefId, usize>,
    failed: HashMap<usize, Unsupported>,
}

/// The state of the function being lowered.
struct Cx {
    module: usize,
    locals: Vec<Ty>,
    /// Locals by (module, binding id): a callee's parameters are bound in the
    /// caller while its preconditions are checked.
    names: HashMap<(usize, String), Local>,
    olds: HashMap<(usize, Span), Local>,
    result: Option<Local>,
    out: Vec<Vec<Stmt>>,
    callees: HashSet<usize>,
}

impl Cx {
    fn new(module: usize) -> Self {
        Cx {
            module,
            locals: Vec::new(),
            names: HashMap::new(),
            olds: HashMap::new(),
            result: None,
            out: vec![Vec::new()],
            callees: HashSet::new(),
        }
    }

    fn local(&mut self, ty: Ty) -> Local {
        self.locals.push(ty);
        self.locals.len() - 1
    }

    fn emit(&mut self, s: Stmt) {
        self.out.last_mut().expect("a statement list").push(s);
    }

    fn set(&mut self, ty: Ty, rv: Rvalue) -> Operand {
        let l = self.local(ty);
        self.emit(Stmt::Set(l, rv));
        Operand::Local(l)
    }

    /// Runs `f` with a fresh statement list and returns what it emitted.
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<(Vec<Stmt>, T)> {
        self.out.push(Vec::new());
        let r = f(self);
        let stmts = self.out.pop().expect("the list pushed above");
        r.map(|v| (stmts, v))
    }

    fn take(&mut self) -> Vec<Stmt> {
        std::mem::take(self.out.last_mut().expect("a statement list"))
    }
}

fn text(s: &str) -> Part {
    Part::Text(s.to_string())
}

impl<'e, 'a> Lowering<'e, 'a> {
    pub(crate) fn new(
        env: &'e Env<'a>,
        proven: &'e HashSet<(usize, Span)>,
        paths: &'e [String],
    ) -> Self {
        Lowering {
            env,
            proven,
            paths,
            lines: HashMap::new(),
            funcs: Vec::new(),
            calls: Vec::new(),
            by_def: HashMap::new(),
            failed: HashMap::new(),
        }
    }

    /// Lowers the entry points and every function they reach. Each entry gets
    /// its number in the program, or the first construct that stops it.
    pub(crate) fn program(mut self, entries: &[EntryPoint<'a>]) -> (Program, Vec<R<usize>>) {
        let roots: Vec<R<usize>> = entries
            .iter()
            .map(|entry| match entry {
                EntryPoint::Fn(def) => self.main(def),
                EntryPoint::Test { module, decl } => self.test(*module, decl),
            })
            .collect();
        let mut keep: Vec<usize> = Vec::new();
        let mut results = Vec::new();
        let mut entry_funcs = Vec::new();
        for root in roots {
            let reached = root.and_then(|f| self.reached(f).map(|all| (f, all)));
            match reached {
                Ok((f, all)) => {
                    for g in all {
                        if !keep.contains(&g) {
                            keep.push(g);
                        }
                    }
                    results.push(Ok(entry_funcs.len()));
                    entry_funcs.push(f);
                }
                Err(u) => results.push(Err(u)),
            }
        }
        keep.sort_unstable();
        let index: HashMap<usize, usize> = keep.iter().enumerate().map(|(i, f)| (*f, i)).collect();
        let funcs = keep
            .iter()
            .map(|f| {
                let mut func = self.funcs[*f].take().expect("a lowered function");
                renumber(&mut func.body, &index);
                renumber(&mut func.post, &index);
                func
            })
            .collect();
        let program = Program {
            funcs,
            entries: entry_funcs.iter().map(|f| index[f]).collect(),
        };
        (program, results)
    }

    /// Every function `root` can call, or why one of them cannot be compiled.
    fn reached(&self, root: usize) -> R<Vec<usize>> {
        let mut seen = vec![root];
        let mut i = 0;
        while i < seen.len() {
            let f = seen[i];
            if let Some(u) = self.failed.get(&f) {
                return Err(u.clone());
            }
            let mut next: Vec<usize> = self.calls[f].iter().copied().collect();
            next.sort_unstable();
            for g in next {
                if !seen.contains(&g) {
                    seen.push(g);
                }
            }
            i += 1;
        }
        Ok(seen)
    }

    fn main(&mut self, def: &DefId) -> R<usize> {
        let f = self.function(def, None)?;
        if let Some(Item::Fn { module, sig }) = self.env.items.get(def)
            && !sig.params.is_empty()
        {
            return Err(self.unsupported(
                *module,
                sig.name.span,
                "`main` with capability parameters: compiled programs cannot do I/O yet",
            ));
        }
        Ok(f)
    }

    fn test(&mut self, module: usize, decl: &'a TestDecl) -> R<usize> {
        if let Some(p) = decl.params.first() {
            let span = match p {
                Param::Named { name, .. } => name.span,
                Param::SelfParam(s) | Param::VarSelf(s) => *s,
            };
            return Err(self.unsupported(
                module,
                span,
                "a test with capability parameters: compiled code has no fakes yet",
            ));
        }
        let mut cx = Cx::new(module);
        let result = cx.local(Ty::Unit);
        self.block(&mut cx, &decl.body)?;
        cx.emit(Stmt::Return(Operand::Unit));
        let body = cx.take();
        self.push(
            Func {
                name: format!("test \"{}\"", decl.name),
                params: Vec::new(),
                locals: cx.locals,
                ret: Ty::Unit,
                body,
                result,
                post: Vec::new(),
            },
            cx.callees,
        )
    }

    fn push(&mut self, func: Func, callees: HashSet<usize>) -> R<usize> {
        self.funcs.push(Some(func));
        self.calls.push(callees);
        Ok(self.funcs.len() - 1)
    }

    fn unsupported(&self, module: usize, span: Span, what: &str) -> Unsupported {
        Unsupported {
            module,
            span,
            what: what.to_string(),
        }
    }

    fn site(&mut self, module: usize, span: Span) -> Site {
        let src = self.env.modules[module].src;
        let pos = self
            .lines
            .entry(module)
            .or_insert_with(|| LineIndex::new(src))
            .position(span.lo);
        let path = self.paths.get(module).map_or("?", String::as_str);
        Site {
            module,
            span,
            location: format!("{path}:{}:{}", pos.line, pos.col),
        }
    }

    fn src(&self, module: usize, span: Span) -> &'a str {
        self.env.modules[module]
            .src
            .get(span.lo..span.hi)
            .unwrap_or("?")
    }

    fn proved(&self, module: usize, span: Span) -> bool {
        self.proven.contains(&(module, span))
    }

    // ------------------------------------------------------------ types

    fn ir_ty(&self, module: usize, span: Span, ty: &CheckedTy) -> R<Ty> {
        match ty {
            CheckedTy::Named(def, args) if args.is_empty() => match def.0.as_str() {
                "std.prelude::Int" => Ok(Ty::Int),
                "std.prelude::Float" => Ok(Ty::Float),
                "std.prelude::Bool" => Ok(Ty::Bool),
                "std.prelude::Unit" => Ok(Ty::Unit),
                other => Err(self.unsupported(
                    module,
                    span,
                    &format!(
                        "values of type `{}`: compiled code handles Int, Float and Bool only",
                        short(other)
                    ),
                )),
            },
            other => Err(self.unsupported(
                module,
                span,
                &format!(
                    "values of type `{other}`: compiled code handles Int, Float and Bool only"
                ),
            )),
        }
    }

    fn ty_of(&self, cx: &Cx, e: &Expr) -> R<Ty> {
        match self.env.modules[cx.module].types.get(&e.span) {
            Some(t) => self.ir_ty(cx.module, e.span, t),
            None => Err(self.unsupported(cx.module, e.span, "an expression without a known type")),
        }
    }

    fn declared(&self, module: usize, t: &Type) -> R<Ty> {
        self.ir_ty(module, t.span, &self.env.lower(module, t))
    }

    // ------------------------------------------------------------ functions

    /// The function `def`, lowered once. `site` is where it is called from.
    fn function(&mut self, def: &DefId, site: Option<(usize, Span)>) -> R<usize> {
        if let Some(&i) = self.by_def.get(def) {
            return Ok(i);
        }
        let Some(Item::Fn { module, sig }) = self.env.items.get(def) else {
            let (m, span) = site.unwrap_or((0, Span::new(0, 0)));
            return Err(self.unsupported(m, span, "a call of something other than a function"));
        };
        let (module, sig) = (*module, *sig);
        if let Some((m, span)) = site
            && self.body_of(module, sig).is_none()
        {
            let what = format!("the built-in function `{}`", sig.name.name);
            return Err(self.unsupported(m, span, &what));
        }
        let index = self.funcs.len();
        self.funcs.push(None);
        self.calls.push(HashSet::new());
        self.by_def.insert(def.clone(), index);
        match self.fn_decl(module, sig) {
            Ok((func, callees)) => {
                self.funcs[index] = Some(func);
                self.calls[index] = callees;
            }
            Err(u) => {
                self.failed.insert(index, u);
            }
        }
        Ok(index)
    }

    fn body_of(&self, module: usize, sig: &'a FnSig) -> Option<&'a Block> {
        self.env.modules[module]
            .ast
            .decls
            .iter()
            .find_map(|d| match &d.kind {
                DeclKind::Fn(f) if std::ptr::eq(&f.sig, sig) => Some(&f.body),
                _ => None,
            })
    }

    fn fn_decl(&mut self, module: usize, sig: &'a FnSig) -> R<(Func, HashSet<usize>)> {
        let name = &sig.name;
        let Some(body) = self.body_of(module, sig) else {
            return Err(self.unsupported(
                module,
                name.span,
                &format!("the built-in function `{}`", name.name),
            ));
        };
        if let Some(g) = sig.generics.first() {
            return Err(self.unsupported(module, g.name.span, "a generic function"));
        }
        let mut cx = Cx::new(module);
        let mut params = Vec::new();
        for p in &sig.params {
            match p {
                Param::Named {
                    name: pname,
                    ty,
                    mutable,
                } => {
                    if *mutable {
                        return Err(self.unsupported(module, pname.span, "a `var` parameter"));
                    }
                    let l = cx.local(self.declared(module, ty)?);
                    cx.names
                        .insert((module, format!("local:{}", pname.span.lo)), l);
                    params.push(l);
                }
                Param::SelfParam(s) | Param::VarSelf(s) => {
                    return Err(self.unsupported(module, *s, "a method"));
                }
            }
        }
        let ret = match &sig.ret {
            Some(t) => self.declared(module, t)?,
            None => Ty::Unit,
        };
        let result = cx.local(ret);
        let mut olds = Vec::new();
        for e in &sig.ensures {
            crate::interp::find_olds(self.env, module, e, &mut olds);
        }
        for call in olds {
            if let ExprKind::Call { args, .. } = &call.kind
                && let [arg] = args.as_slice()
            {
                let v = self.expr(&mut cx, &arg.value)?;
                let ty = self.ty_of(&cx, &arg.value)?;
                let l = cx.local(ty);
                cx.emit(Stmt::Set(l, Rvalue::Use(v)));
                cx.olds.insert((module, call.span), l);
            }
        }
        let value = self.block(&mut cx, body)?;
        cx.emit(Stmt::Return(value));
        let body = cx.take();
        cx.result = Some(result);
        if let Some(t) = &sig.ret
            && !self.proved(module, t.span)
        {
            self.refinement(
                &mut cx,
                module,
                t,
                Operand::Local(result),
                ret,
                "the result",
                None,
            )?;
        }
        for e in &sig.ensures {
            if self.proved(module, e.span) {
                continue;
            }
            let ok = self.expr(&mut cx, e)?;
            let message = vec![
                Part::Text(format!(
                    "`{}` promises `{}`, but the result is ",
                    name.name,
                    self.src(module, e.span)
                )),
                Part::Value(Operand::Local(result), ret),
            ];
            let site = self.site(module, e.span);
            self.check(&mut cx, ok, message, site);
        }
        let post = cx.take();
        let func = Func {
            name: name.name.clone(),
            params,
            locals: cx.locals,
            ret,
            body,
            result,
            post,
        };
        Ok((func, cx.callees))
    }

    /// Fails at `site` with `message` unless `ok`.
    fn check(&mut self, cx: &mut Cx, ok: Operand, message: Vec<Part>, site: Site) {
        cx.emit(Stmt::If {
            cond: ok,
            then: Vec::new(),
            els: vec![Stmt::Fail { message, site }],
        });
    }

    // ------------------------------------------------------------ refinements

    /// Checks the refinements of `t` (declared in `module`) on `subject`. A
    /// failure is reported at the refinement, or at `blame` when the caller
    /// passed the value.
    #[allow(clippy::too_many_arguments)]
    fn refinement(
        &mut self,
        cx: &mut Cx,
        module: usize,
        t: &'a Type,
        subject: Operand,
        ty: Ty,
        what: &str,
        blame: Option<(usize, Span)>,
    ) -> R<()> {
        match &t.kind {
            TypeKind::Refined { base, refinement } => {
                self.refinement(cx, module, base, subject, ty, what, blame)?;
                let saved = std::mem::replace(&mut cx.module, module);
                let ok = self.holds(cx, refinement, subject, ty);
                cx.module = saved;
                let ok = ok?;
                let message = vec![
                    Part::Text(format!(
                        "{what} must satisfy `{}`, but it is ",
                        self.src(module, refinement.span)
                    )),
                    Part::Value(subject, ty),
                ];
                let (m, span) = blame.unwrap_or((module, refinement.span));
                let site = self.site(m, span);
                self.check(cx, ok, message, site);
            }
            TypeKind::Named { path, .. } => {
                let def = path
                    .iter()
                    .rev()
                    .find_map(|i| self.env.def_at(module, i.span))
                    .cloned();
                if let Some(Item::Alias { module: am, decl }) =
                    def.as_ref().and_then(|d| self.env.items.get(d))
                {
                    return self.refinement(cx, *am, &decl.ty, subject, ty, what, blame);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether `subject` satisfies `r`, evaluated in the current module.
    fn holds(&mut self, cx: &mut Cx, r: &'a Refinement, subject: Operand, ty: Ty) -> R<Operand> {
        let m = cx.module;
        match &r.kind {
            RefinementKind::Compare { op, value } => {
                let other = self.expr(cx, value)?;
                let op = self.comparison(m, *op, r.span)?;
                if ty == Ty::Float {
                    // The interpreter cannot order NaN, and says so.
                    self.ordered(cx, subject, r.span)?;
                    self.ordered(cx, other, r.span)?;
                }
                let site = self.site(m, r.span);
                Ok(cx.set(
                    Ty::Bool,
                    Rvalue::Binary {
                        op,
                        ty,
                        lhs: subject,
                        rhs: other,
                        site,
                    },
                ))
            }
            RefinementKind::Range { lo, hi } => {
                let lo = self.expr(cx, lo)?;
                let hi = self.expr(cx, hi)?;
                let site = self.site(m, r.span);
                let above = cx.set(
                    Ty::Bool,
                    Rvalue::Binary {
                        op: Op::Ge,
                        ty,
                        lhs: subject,
                        rhs: lo,
                        site: site.clone(),
                    },
                );
                let below = cx.set(
                    Ty::Bool,
                    Rvalue::Binary {
                        op: Op::Lt,
                        ty,
                        lhs: subject,
                        rhs: hi,
                        site,
                    },
                );
                Ok(self.both(cx, above, below))
            }
            RefinementKind::Predicate { name, args } => {
                let Some(def) = self.env.def_at(m, name.span).cloned() else {
                    return Ok(Operand::Bool(true));
                };
                let Some(Item::Fn { sig, .. }) = self.env.items.get(&def) else {
                    return Ok(Operand::Bool(true));
                };
                let first = sig.params.iter().find_map(|p| match p {
                    Param::Named { name, .. } => Some(name.name.clone()),
                    _ => None,
                });
                let mut values = vec![(first, subject)];
                for a in args {
                    let v = self.expr(cx, &a.value)?;
                    values.push((a.label.as_ref().map(|l| l.name.clone()), v));
                }
                self.call_fn(cx, &def, values, r.span, Ty::Bool)
            }
            RefinementKind::Not(inner) => {
                let v = self.holds(cx, inner, subject, ty)?;
                Ok(cx.set(Ty::Bool, Rvalue::Not(v)))
            }
            RefinementKind::All(items) | RefinementKind::Any(items) => {
                let all = matches!(r.kind, RefinementKind::All(_));
                let res = cx.local(Ty::Bool);
                cx.emit(Stmt::Set(res, Rvalue::Use(Operand::Bool(all))));
                for item in items {
                    let (stmts, v) = cx.nested(|cx| self.holds(cx, item, subject, ty))?;
                    let mut stmts = stmts;
                    stmts.push(Stmt::Set(res, Rvalue::Use(v)));
                    let (then, els) = if all {
                        (stmts, Vec::new())
                    } else {
                        (Vec::new(), stmts)
                    };
                    cx.emit(Stmt::If {
                        cond: Operand::Local(res),
                        then,
                        els,
                    });
                }
                Ok(Operand::Local(res))
            }
        }
    }

    /// Fails with "cannot compare" if `x` is NaN.
    fn ordered(&mut self, cx: &mut Cx, x: Operand, span: Span) -> R<()> {
        let site = self.site(cx.module, span);
        let ok = cx.set(
            Ty::Bool,
            Rvalue::Binary {
                op: Op::Eq,
                ty: Ty::Float,
                lhs: x,
                rhs: x,
                site: site.clone(),
            },
        );
        self.check(cx, ok, vec![text("cannot compare")], site);
        Ok(())
    }

    fn both(&mut self, cx: &mut Cx, a: Operand, b: Operand) -> Operand {
        let res = cx.local(Ty::Bool);
        cx.emit(Stmt::If {
            cond: a,
            then: vec![Stmt::Set(res, Rvalue::Use(b))],
            els: vec![Stmt::Set(res, Rvalue::Use(Operand::Bool(false)))],
        });
        Operand::Local(res)
    }

    fn comparison(&self, m: usize, op: BinOp, span: Span) -> R<Op> {
        Ok(match op {
            BinOp::Eq => Op::Eq,
            BinOp::Ne => Op::Ne,
            BinOp::Lt => Op::Lt,
            BinOp::Le => Op::Le,
            BinOp::Gt => Op::Gt,
            BinOp::Ge => Op::Ge,
            _ => return Err(self.unsupported(m, span, "this refinement operator")),
        })
    }

    // ------------------------------------------------------------ statements

    fn block(&mut self, cx: &mut Cx, b: &'a Block) -> R<Operand> {
        let mut last = Operand::Unit;
        for (i, s) in b.stmts.iter().enumerate() {
            match &s.kind {
                StmtKind::Expr(e) if i + 1 == b.stmts.len() => last = self.expr(cx, e)?,
                _ => self.stmt(cx, s)?,
            }
        }
        Ok(last)
    }

    fn stmt(&mut self, cx: &mut Cx, s: &'a crate::ast::Stmt) -> R<()> {
        let m = cx.module;
        match &s.kind {
            StmtKind::Let {
                name, ty, value, ..
            } => {
                let v = self.expr(cx, value)?;
                let vt = self.ty_of(cx, value)?;
                if let Some(t) = ty {
                    self.refinement(cx, m, t, v, vt, &name.name, None)?;
                }
                let l = cx.local(vt);
                cx.emit(Stmt::Set(l, Rvalue::Use(v)));
                cx.names.insert((m, format!("local:{}", name.span.lo)), l);
            }
            StmtKind::Assign { target, value } => {
                let v = self.expr(cx, value)?;
                let ExprKind::Name(_) = target.kind else {
                    return Err(self.unsupported(m, target.span, "assigning to a field"));
                };
                let l = self.place(cx, target.span)?;
                cx.emit(Stmt::Set(l, Rvalue::Use(v)));
            }
            StmtKind::Return(v) => {
                let v = match v {
                    Some(e) => self.expr(cx, e)?,
                    None => Operand::Unit,
                };
                cx.emit(Stmt::Return(v));
            }
            StmtKind::Break => cx.emit(Stmt::Break),
            StmtKind::Continue => cx.emit(Stmt::Continue),
            StmtKind::While {
                cond,
                invariants,
                body,
            } => {
                self.invariants(cx, invariants, "on entry")?;
                let (body, ()) = cx.nested(|cx| {
                    let c = self.expr(cx, cond)?;
                    cx.emit(Stmt::If {
                        cond: c,
                        then: Vec::new(),
                        els: vec![Stmt::Break],
                    });
                    self.block(cx, body).map(|_| ())
                })?;
                let (step, ()) =
                    cx.nested(|cx| self.invariants(cx, invariants, "after an iteration"))?;
                cx.emit(Stmt::Loop { body, step });
            }
            StmtKind::For {
                var,
                iter,
                invariants,
                body,
            } => self.for_range(cx, var.as_ref(), iter, invariants, body)?,
            StmtKind::Assert(e) => {
                let ok = self.expr(cx, e)?;
                let message = vec![Part::Text(format!(
                    "assertion failed: {}",
                    self.src(m, e.span)
                ))];
                let site = self.site(m, e.span);
                self.check(cx, ok, message, site);
            }
            StmtKind::Note(_) => {}
            StmtKind::Expr(e) => {
                self.expr(cx, e)?;
            }
        }
        Ok(())
    }

    /// A `for` over `lo..hi`. In an invariant, the variable is the next
    /// position (D086).
    fn for_range(
        &mut self,
        cx: &mut Cx,
        var: Option<&Ident>,
        iter: &'a Expr,
        invariants: &'a [Expr],
        body: &'a Block,
    ) -> R<()> {
        let m = cx.module;
        let ExprKind::Binary {
            op: BinOp::Range,
            lhs,
            rhs,
        } = &iter.kind
        else {
            return Err(self.unsupported(m, iter.span, "a `for` over anything but `lo..hi`"));
        };
        let lo = self.expr(cx, lhs)?;
        let hi = self.expr(cx, rhs)?;
        let i = cx.local(Ty::Int);
        let end = cx.local(Ty::Int);
        cx.emit(Stmt::Set(i, Rvalue::Use(lo)));
        cx.emit(Stmt::Set(end, Rvalue::Use(hi)));
        let item = var.map(|v| {
            let l = cx.local(Ty::Int);
            cx.names.insert((m, format!("local:{}", v.span.lo)), l);
            l
        });
        let bind = |cx: &mut Cx| {
            if let Some(l) = item {
                cx.emit(Stmt::Set(l, Rvalue::Use(Operand::Local(i))));
            }
        };
        bind(cx);
        self.invariants(cx, invariants, "on entry")?;
        let site = self.site(m, iter.span);
        let (body, ()) = cx.nested(|cx| {
            let more = cx.set(
                Ty::Bool,
                Rvalue::Binary {
                    op: Op::Lt,
                    ty: Ty::Int,
                    lhs: Operand::Local(i),
                    rhs: Operand::Local(end),
                    site: site.clone(),
                },
            );
            cx.emit(Stmt::If {
                cond: more,
                then: Vec::new(),
                els: vec![Stmt::Break],
            });
            bind(cx);
            self.block(cx, body).map(|_| ())
        })?;
        let (step, ()) = cx.nested(|cx| {
            cx.emit(Stmt::Set(
                i,
                Rvalue::Binary {
                    op: Op::Add,
                    ty: Ty::Int,
                    lhs: Operand::Local(i),
                    rhs: Operand::Int(1),
                    site,
                },
            ));
            bind(cx);
            self.invariants(cx, invariants, "after an iteration")
        })?;
        cx.emit(Stmt::Loop { body, step });
        Ok(())
    }

    fn invariants(&mut self, cx: &mut Cx, invariants: &'a [Expr], when: &str) -> R<()> {
        let m = cx.module;
        for inv in invariants {
            let ok = self.expr(cx, inv)?;
            let message = vec![Part::Text(format!(
                "loop invariant `{}` does not hold {when}",
                self.src(m, inv.span)
            ))];
            let site = self.site(m, inv.span);
            self.check(cx, ok, message, site);
        }
        Ok(())
    }

    /// The local a name refers to.
    fn place(&self, cx: &Cx, span: Span) -> R<Local> {
        let m = cx.module;
        let def = self.env.def_at(m, span);
        match def.and_then(|d| cx.names.get(&(m, d.0.clone()))) {
            Some(l) => Ok(*l),
            None => Err(self.unsupported(m, span, "a name compiled code cannot reach")),
        }
    }

    // ------------------------------------------------------------ expressions

    fn expr(&mut self, cx: &mut Cx, e: &'a Expr) -> R<Operand> {
        let m = cx.module;
        match &e.kind {
            ExprKind::Lit(Lit::Int(t)) => match crate::interp::parse_int(t).map(i64::try_from) {
                Some(Ok(n)) => Ok(Operand::Int(n)),
                _ => Err(self.unsupported(m, e.span, "an integer literal beyond 64 bits")),
            },
            ExprKind::Lit(Lit::Float(t)) => Ok(Operand::Float(
                t.replace('_', "").parse().unwrap_or(f64::NAN),
            )),
            ExprKind::Lit(Lit::Bool(b)) => Ok(Operand::Bool(*b)),
            ExprKind::Name(_) => self.name(cx, e.span),
            ExprKind::Field { name, .. } if self.env.def_at(m, name.span).is_some() => {
                self.name(cx, name.span)
            }
            ExprKind::Hole(name) => {
                let hole = name.as_deref().map_or("?".to_string(), |n| format!("?{n}"));
                let site = self.site(m, e.span);
                cx.emit(Stmt::Fail {
                    message: vec![Part::Text(format!("reached the unfilled hole `{hole}`"))],
                    site,
                });
                Ok(Operand::Unit)
            }
            ExprKind::Unary { op, operand } => {
                let v = self.expr(cx, operand)?;
                Ok(match op {
                    UnaryOp::Not => cx.set(Ty::Bool, Rvalue::Not(v)),
                    UnaryOp::Neg => {
                        let ty = self.ty_of(cx, operand)?;
                        let site = self.site(m, e.span);
                        cx.set(
                            ty,
                            Rvalue::Neg {
                                ty,
                                operand: v,
                                site,
                            },
                        )
                    }
                })
            }
            ExprKind::Binary { op, lhs, rhs } => self.binary(cx, *op, lhs, rhs, e.span),
            ExprKind::Call { callee, args } => self.call(cx, e, callee, args),
            ExprKind::If {
                branches,
                else_block,
            } => {
                let ty = self.ty_of(cx, e).unwrap_or(Ty::Unit);
                let res = cx.local(ty);
                let mut els = match else_block {
                    Some(b) => {
                        let (mut stmts, v) = cx.nested(|cx| self.block(cx, b))?;
                        stmts.push(Stmt::Set(res, Rvalue::Use(v)));
                        stmts
                    }
                    None => Vec::new(),
                };
                for b in branches.iter().rev() {
                    let (mut stmts, (c, then)) = cx.nested(|cx| {
                        let c = self.expr(cx, &b.cond)?;
                        let (mut then, v) = cx.nested(|cx| self.block(cx, &b.body))?;
                        then.push(Stmt::Set(res, Rvalue::Use(v)));
                        Ok((c, then))
                    })?;
                    stmts.push(Stmt::If { cond: c, then, els });
                    els = stmts;
                }
                for s in els {
                    cx.emit(s);
                }
                Ok(Operand::Local(res))
            }
            ExprKind::Match { scrutinee, arms } => self.matching(cx, e, scrutinee, arms),
            ExprKind::Lit(Lit::Str(_)) | ExprKind::Interpolated(_) => {
                Err(self.unsupported(m, e.span, "strings"))
            }
            ExprKind::List(_) => Err(self.unsupported(m, e.span, "lists")),
            ExprKind::Record { .. } | ExprKind::With { .. } | ExprKind::Field { .. } => {
                Err(self.unsupported(m, e.span, "records"))
            }
            ExprKind::Try(_) => Err(self.unsupported(m, e.span, "the `?` operator")),
            ExprKind::Lambda { .. } => Err(self.unsupported(m, e.span, "lambdas")),
            ExprKind::SelfRef => Err(self.unsupported(m, e.span, "methods")),
            ExprKind::Error => Err(self.unsupported(m, e.span, "a broken expression")),
        }
    }

    fn name(&mut self, cx: &mut Cx, span: Span) -> R<Operand> {
        let m = cx.module;
        let Some(def) = self.env.def_at(m, span).cloned() else {
            return Err(self.unsupported(m, span, "an unresolved name"));
        };
        if def.0.starts_with("local:") {
            return self.place(cx, span).map(Operand::Local);
        }
        if def.0 == "builtin::result" {
            return cx
                .result
                .map(Operand::Local)
                .ok_or_else(|| self.unsupported(m, span, "`result` outside `ensures`"));
        }
        match self.env.items.get(&def) {
            Some(Item::Const { module, decl }) => {
                let saved = std::mem::replace(&mut cx.module, *module);
                let v = self.expr(cx, &decl.value);
                cx.module = saved;
                v
            }
            Some(Item::Variant { enum_id, .. }) if enum_id.0 == "std.prelude::Unit" => {
                Ok(Operand::Unit)
            }
            Some(Item::Variant { .. }) => Err(self.unsupported(m, span, "enums")),
            Some(Item::Fn { .. }) => Err(self.unsupported(m, span, "a function used as a value")),
            _ => Err(self.unsupported(m, span, "this name")),
        }
    }

    fn binary(
        &mut self,
        cx: &mut Cx,
        op: BinOp,
        lhs: &'a Expr,
        rhs: &'a Expr,
        span: Span,
    ) -> R<Operand> {
        let m = cx.module;
        if matches!(op, BinOp::And | BinOp::Or | BinOp::Implies) {
            let a = self.expr(cx, lhs)?;
            let res = cx.local(Ty::Bool);
            let (mut evaluated, b) = cx.nested(|cx| self.expr(cx, rhs))?;
            evaluated.push(Stmt::Set(res, Rvalue::Use(b)));
            let constant = vec![Stmt::Set(res, Rvalue::Use(Operand::Bool(op != BinOp::And)))];
            let (then, els) = match op {
                BinOp::Or => (constant, evaluated),
                _ => (evaluated, constant),
            };
            cx.emit(Stmt::If { cond: a, then, els });
            return Ok(Operand::Local(res));
        }
        if op == BinOp::Range {
            return Err(self.unsupported(m, span, "a range outside a `for` header"));
        }
        let a = self.expr(cx, lhs)?;
        let b = self.expr(cx, rhs)?;
        let ty = self.ty_of(cx, lhs)?;
        let op = match op {
            BinOp::Add => Op::Add,
            BinOp::Sub => Op::Sub,
            BinOp::Mul => Op::Mul,
            BinOp::Div => Op::Div,
            BinOp::Rem => Op::Rem,
            other => self.comparison(m, other, span)?,
        };
        let valid = match ty {
            Ty::Int | Ty::Float => true,
            Ty::Bool | Ty::Unit => matches!(op, Op::Eq | Op::Ne),
        };
        if !valid {
            return Err(self.unsupported(m, span, "this operator on these operands"));
        }
        if ty == Ty::Unit {
            return Ok(Operand::Bool(op == Op::Eq));
        }
        let result = if op.is_comparison() { Ty::Bool } else { ty };
        let site = self.site(m, span);
        Ok(cx.set(
            result,
            Rvalue::Binary {
                op,
                ty,
                lhs: a,
                rhs: b,
                site,
            },
        ))
    }

    fn matching(
        &mut self,
        cx: &mut Cx,
        e: &'a Expr,
        scrutinee: &'a Expr,
        arms: &'a [MatchArm],
    ) -> R<Operand> {
        let m = cx.module;
        let v = self.expr(cx, scrutinee)?;
        let vt = self.ty_of(cx, scrutinee)?;
        let ty = self.ty_of(cx, e).unwrap_or(Ty::Unit);
        let res = cx.local(ty);
        let matched = cx.local(Ty::Bool);
        cx.emit(Stmt::Set(matched, Rvalue::Use(Operand::Bool(false))));
        for arm in arms {
            let (stmts, ()) = cx.nested(|cx| {
                let cond = self.pattern(cx, &arm.pattern, v, vt)?;
                let (mut inner, ()) = cx.nested(|cx| {
                    if let PatternKind::Binding(_) = arm.pattern.kind {
                        let l = cx.local(vt);
                        cx.emit(Stmt::Set(l, Rvalue::Use(v)));
                        cx.names
                            .insert((m, format!("local:{}", arm.pattern.span.lo)), l);
                    }
                    Ok(())
                })?;
                let (mut taken, value) = cx.nested(|cx| self.block(cx, &arm.body))?;
                taken.push(Stmt::Set(res, Rvalue::Use(value)));
                taken.push(Stmt::Set(matched, Rvalue::Use(Operand::Bool(true))));
                match &arm.guard {
                    Some(g) => {
                        let (mut guard, ok) = cx.nested(|cx| self.expr(cx, g))?;
                        guard.push(Stmt::If {
                            cond: ok,
                            then: taken,
                            els: Vec::new(),
                        });
                        inner.extend(guard);
                    }
                    None => inner.extend(taken),
                }
                cx.emit(Stmt::If {
                    cond,
                    then: inner,
                    els: Vec::new(),
                });
                Ok(())
            })?;
            cx.emit(Stmt::If {
                cond: Operand::Local(matched),
                then: Vec::new(),
                els: stmts,
            });
        }
        let site = self.site(m, e.span);
        self.check(
            cx,
            Operand::Local(matched),
            vec![text("no `case` matches "), Part::Value(v, vt)],
            site,
        );
        Ok(Operand::Local(res))
    }

    fn pattern(&mut self, cx: &mut Cx, p: &'a Pattern, v: Operand, vt: Ty) -> R<Operand> {
        let m = cx.module;
        let literal = match &p.kind {
            PatternKind::Wildcard | PatternKind::Binding(_) => return Ok(Operand::Bool(true)),
            PatternKind::Lit { negative, lit } => match lit {
                Lit::Int(t) => {
                    let n = crate::interp::parse_int(t)
                        .map(|n| if *negative { -n } else { n })
                        .and_then(|n| i64::try_from(n).ok());
                    match n {
                        Some(n) => Operand::Int(n),
                        None => {
                            return Err(self.unsupported(m, p.span, "an integer beyond 64 bits"));
                        }
                    }
                }
                Lit::Float(t) => {
                    let x: f64 = t.replace('_', "").parse().unwrap_or(f64::NAN);
                    Operand::Float(if *negative { -x } else { x })
                }
                Lit::Bool(b) => Operand::Bool(*b),
                Lit::Str(_) => return Err(self.unsupported(m, p.span, "strings")),
            },
            PatternKind::Ctor { .. } => return Err(self.unsupported(m, p.span, "enums")),
            PatternKind::Error => return Err(self.unsupported(m, p.span, "a broken pattern")),
        };
        let site = self.site(m, p.span);
        Ok(cx.set(
            Ty::Bool,
            Rvalue::Binary {
                op: Op::Eq,
                ty: vt,
                lhs: v,
                rhs: literal,
                site,
            },
        ))
    }

    // ------------------------------------------------------------ calls

    fn call(&mut self, cx: &mut Cx, e: &'a Expr, callee: &'a Expr, args: &'a [Arg]) -> R<Operand> {
        let m = cx.module;
        let target = match &callee.kind {
            ExprKind::Name(_) => Some(callee.span),
            ExprKind::Field { name, .. } => Some(name.span),
            _ => None,
        };
        let Some(def) = target.and_then(|s| self.env.def_at(m, s)).cloned() else {
            return Err(self.unsupported(m, callee.span, "a method call"));
        };
        if def.0 == "builtin::old" {
            if let Some(l) = cx.olds.get(&(m, e.span)) {
                return Ok(Operand::Local(*l));
            }
            return match args {
                [arg] => self.expr(cx, &arg.value),
                _ => Err(self.unsupported(m, e.span, "`old` without one argument")),
            };
        }
        if !matches!(self.env.items.get(&def), Some(Item::Fn { .. })) {
            return Err(self.unsupported(
                m,
                callee.span,
                "a call of something other than a function",
            ));
        }
        let ret = self.ty_of(cx, e)?;
        let mut values = Vec::new();
        for a in args {
            let v = self.expr(cx, &a.value)?;
            values.push((a.label.as_ref().map(|l| l.name.clone()), v));
        }
        self.call_fn(cx, &def, values, e.span, ret)
    }

    /// Calls `def` with evaluated arguments: checks the parameters'
    /// refinements and the preconditions here, blaming the call at `span`.
    fn call_fn(
        &mut self,
        cx: &mut Cx,
        def: &DefId,
        values: Vec<(Option<String>, Operand)>,
        span: Span,
        ret: Ty,
    ) -> R<Operand> {
        let m = cx.module;
        let Some(Item::Fn { module: cm, sig }) = self.env.items.get(def) else {
            return Err(self.unsupported(m, span, "a call of something other than a function"));
        };
        let (cm, sig) = (*cm, *sig);
        let func = self.function(def, Some((m, span)))?;
        cx.callees.insert(func);
        let named: Vec<(&'a Ident, &'a Type)> = sig
            .params
            .iter()
            .filter_map(|p| match p {
                Param::Named { name, ty, .. } => Some((name, ty)),
                _ => None,
            })
            .collect();
        let checked = !self.proved(m, span);
        let mut bound: Vec<Option<Local>> = vec![None; named.len()];
        let mut saved = Vec::new();
        let mut positional = 0..named.len();
        let mut outcome = Ok(());
        for (label, v) in values {
            let slot = match &label {
                Some(l) => named.iter().position(|(n, _)| n.name == *l),
                None => positional.next(),
            };
            let Some(slot) = slot else {
                outcome = Err(self.unsupported(m, span, "an argument without a parameter"));
                break;
            };
            let (pname, pty) = named[slot];
            let ty = match self.declared(cm, pty) {
                Ok(t) => t,
                Err(u) => {
                    outcome = Err(u);
                    break;
                }
            };
            let l = cx.local(ty);
            cx.emit(Stmt::Set(l, Rvalue::Use(v)));
            bound[slot] = Some(l);
            let key = (cm, format!("local:{}", pname.span.lo));
            saved.push((key.clone(), cx.names.insert(key, l)));
            if checked {
                let what = format!("`{}`", pname.name);
                if let Err(u) =
                    self.refinement(cx, cm, pty, Operand::Local(l), ty, &what, Some((m, span)))
                {
                    outcome = Err(u);
                    break;
                }
            }
        }
        if outcome.is_ok() && checked {
            outcome = self.requires(cx, cm, sig, m, span);
        }
        for (key, old) in saved.into_iter().rev() {
            match old {
                Some(l) => cx.names.insert(key, l),
                None => cx.names.remove(&key),
            };
        }
        outcome?;
        let args = bound
            .into_iter()
            .map(|l| l.map(Operand::Local))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| self.unsupported(m, span, "a call with a missing argument"))?;
        let site = self.site(m, span);
        Ok(cx.set(ret, Rvalue::Call { func, args, site }))
    }

    fn requires(&mut self, cx: &mut Cx, cm: usize, sig: &'a FnSig, m: usize, span: Span) -> R<()> {
        for r in &sig.requires {
            let saved = std::mem::replace(&mut cx.module, cm);
            let ok = self.expr(cx, r);
            cx.module = saved;
            let message = vec![Part::Text(format!(
                "`{}` requires `{}`, which this call violates",
                sig.name.name,
                self.src(cm, r.span)
            ))];
            let site = self.site(m, span);
            self.check(cx, ok?, message, site);
        }
        Ok(())
    }
}

fn short(id: &str) -> &str {
    id.rsplit("::").next().unwrap_or(id)
}

/// Rewrites call targets after unused functions are dropped.
fn renumber(stmts: &mut [Stmt], index: &HashMap<usize, usize>) {
    for s in stmts {
        match s {
            Stmt::Set(_, Rvalue::Call { func, .. }) => *func = index[func],
            Stmt::If { then, els, .. } => {
                renumber(then, index);
                renumber(els, index);
            }
            Stmt::Loop { body, step } => {
                renumber(body, index);
                renumber(step, index);
            }
            _ => {}
        }
    }
}
