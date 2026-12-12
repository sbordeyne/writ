//! Walks one module's declarations and resolves every name in them: types,
//! values, constructors, record fields, patterns and imports. Records the
//! results in the side table and reports E0200-E0205, W0200 and W0201.

use super::items::{Item, ItemKind, ModuleItems, nested_key};
use super::scope::{self, Bound, Entry, ModuleScope, Origin, with_suggestion};
use super::{DefId, Local, Reference, Resolution};
use crate::ast::*;
use crate::diagnostic::{Diagnostic, Edit, codes};
use crate::naming::starts_upper;
use crate::span::Span;
use crate::suggest::closest;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalKind {
    Param,
    VarParam,
    SelfParam,
    VarSelf,
    Let,
    Var,
    For,
    Pattern,
    LambdaParam,
    TypeParam,
    /// `result` and `old` inside `ensures`.
    Builtin,
}

impl LocalKind {
    fn as_str(self) -> &'static str {
        match self {
            LocalKind::Param => "param",
            LocalKind::VarParam => "var_param",
            LocalKind::SelfParam => "self",
            LocalKind::VarSelf => "var_self",
            LocalKind::Let => "let",
            LocalKind::Var => "var",
            LocalKind::For => "for",
            LocalKind::Pattern => "pattern",
            LocalKind::LambdaParam => "lambda_param",
            LocalKind::TypeParam => "type_param",
            LocalKind::Builtin => "builtin",
        }
    }

    /// Parameters are part of a signature, so an unused one is not a warning.
    fn warn_if_unused(self) -> bool {
        matches!(
            self,
            LocalKind::Let | LocalKind::Var | LocalKind::For | LocalKind::Pattern
        )
    }

    fn describe(self) -> &'static str {
        match self {
            LocalKind::Param | LocalKind::VarParam | LocalKind::LambdaParam => "parameter",
            LocalKind::TypeParam => "type parameter",
            _ => "variable",
        }
    }
}

struct LocalInfo {
    id: DefId,
    name: String,
    kind: LocalKind,
    span: Span,
    uses: usize,
    /// Replacement that silences W0201 (`_` in a pattern), when there is one.
    unused_fix: Option<String>,
}

#[derive(Default)]
struct Frame {
    values: HashMap<String, usize>,
    types: HashMap<String, usize>,
}

/// What a name or path in an expression refers to.
#[derive(Clone, Copy)]
enum Res<'a> {
    Local,
    Item(&'a Item),
    Module(&'a ModuleItems),
    Unknown,
}

pub(crate) struct Walker<'a> {
    me: &'a ModuleItems,
    all: &'a HashMap<String, ModuleItems>,
    scope: ModuleScope<'a>,
    imports_used: Vec<bool>,
    frames: Vec<Frame>,
    locals: Vec<LocalInfo>,
    refs: Vec<Reference>,
    diags: Vec<Diagnostic>,
    /// The local `self` binding, or the record whose invariant is being walked.
    self_target: Option<DefId>,
    /// Index in `frames` of the first frame of each enclosing lambda.
    lambda_frames: Vec<usize>,
}

pub(crate) fn resolve_module(
    module: &Module,
    src: &str,
    me: &ModuleItems,
    all: &HashMap<String, ModuleItems>,
    mut diags: Vec<Diagnostic>,
) -> (Vec<Diagnostic>, Resolution) {
    let scope = scope::build(module, me, all, &mut diags);
    let mut w = Walker {
        me,
        all,
        scope,
        imports_used: vec![false; module.uses.len()],
        frames: Vec::new(),
        locals: Vec::new(),
        refs: Vec::new(),
        diags,
        self_target: None,
        lambda_frames: Vec::new(),
    };
    w.mark_failed_imports_used();
    for decl in &module.decls {
        w.decl(decl);
    }
    w.report_unused_imports(module, src);
    let resolution = Resolution {
        module: me.name.clone(),
        defs: me.defs.clone(),
        locals: w
            .locals
            .iter()
            .filter(|l| l.kind != LocalKind::Builtin)
            .map(|l| Local {
                id: l.id.clone(),
                name: l.name.clone(),
                kind: l.kind.as_str(),
                span: l.span,
            })
            .collect(),
        references: w.refs,
    };
    let mut diags = w.diags;
    diags.sort_by_key(|d| (d.span.lo, d.code));
    (diags, resolution)
}

impl<'a> Walker<'a> {
    // ------------------------------------------------------------ imports

    /// A failed import was already reported; it must not also be "unused".
    fn mark_failed_imports_used(&mut self) {
        for &i in &self.scope.conflicting {
            self.imports_used[i] = true;
        }
        let maps = [&self.scope.types, &self.scope.values, &self.scope.modules];
        for entry in maps.into_iter().flat_map(|m| m.values()) {
            if let (Bound::Unknown, Origin::Import(i)) = (entry.bound, entry.origin) {
                self.imports_used[i] = true;
            }
        }
    }

    fn report_unused_imports(&mut self, module: &Module, src: &str) {
        for (i, u) in module.uses.iter().enumerate() {
            if self.imports_used[i] {
                continue;
            }
            let name = u.alias.as_ref().or(u.path.last()).expect("non-empty path");
            let line = line_span(src, u.span);
            let d = Diagnostic::warning(
                codes::UNUSED_IMPORT,
                u.span,
                format!("unused import `{}`", name.name),
            )
            .with_help("nothing in this module uses it")
            .with_fix(
                "remove the import",
                vec![Edit {
                    span: line,
                    replacement: String::new(),
                }],
            );
            self.diags.push(d);
        }
    }

    fn mark(&mut self, origin: Origin) {
        if let Origin::Import(i) = origin {
            self.imports_used[i] = true;
        }
    }

    fn scope_type(&mut self, name: &str) -> Option<Entry<'a>> {
        let entry = *self.scope.types.get(name)?;
        self.mark(entry.origin);
        Some(entry)
    }

    fn scope_value(&mut self, name: &str) -> Option<Entry<'a>> {
        let entry = *self.scope.values.get(name)?;
        self.mark(entry.origin);
        Some(entry)
    }

    fn scope_module(&mut self, name: &str) -> Option<Entry<'a>> {
        let entry = *self.scope.modules.get(name)?;
        self.mark(entry.origin);
        Some(entry)
    }

    // ------------------------------------------------------------ frames and locals

    fn push(&mut self) {
        self.frames.push(Frame::default());
    }

    /// Pops a frame and reports its unused variables.
    fn pop(&mut self) {
        let Some(frame) = self.frames.pop() else {
            return;
        };
        let mut unused: Vec<usize> = frame
            .values
            .values()
            .copied()
            .filter(|&i| self.locals[i].uses == 0 && self.locals[i].kind.warn_if_unused())
            .collect();
        unused.sort_unstable();
        for i in unused {
            let local = &self.locals[i];
            let mut d = Diagnostic::warning(
                codes::UNUSED_VARIABLE,
                local.span,
                format!("unused variable `{}`", local.name),
            )
            .with_help("use it or remove it; in a pattern or loop, write `_` instead");
            if let Some(replacement) = &local.unused_fix {
                d = d.with_replacement(local.span, replacement.clone(), "replace with `_`");
            }
            self.diags.push(d);
        }
    }

    fn bind(&mut self, name: &str, span: Span, kind: LocalKind) -> usize {
        self.bind_with_fix(name, span, kind, None)
    }

    fn bind_with_fix(
        &mut self,
        name: &str,
        span: Span,
        kind: LocalKind,
        unused_fix: Option<String>,
    ) -> usize {
        if !matches!(
            kind,
            LocalKind::Builtin | LocalKind::SelfParam | LocalKind::VarSelf
        ) && let Some(what) = self.visible_value(name)
        {
            self.shadowing(name, span, &what);
        }
        let index = self.new_local(name, span, kind, unused_fix);
        if let Some(frame) = self.frames.last_mut() {
            frame.values.insert(name.to_string(), index);
        }
        index
    }

    /// Binds `Self` as a type parameter whose id is `local:{at.lo}`.
    fn bind_self(&mut self, at: Span) {
        let index = self.new_local("Self", at, LocalKind::TypeParam, None);
        if let Some(frame) = self.frames.last_mut() {
            frame.types.insert("Self".to_string(), index);
        }
    }

    fn bind_type(&mut self, name: &Ident) {
        if let Some(what) = self.visible_type(&name.name) {
            self.shadowing(&name.name, name.span, &what);
        }
        let index = self.new_local(&name.name, name.span, LocalKind::TypeParam, None);
        if let Some(frame) = self.frames.last_mut() {
            frame.types.insert(name.name.clone(), index);
        }
    }

    fn new_local(&mut self, name: &str, span: Span, kind: LocalKind, fix: Option<String>) -> usize {
        let id = match kind {
            LocalKind::Builtin => DefId(format!("builtin::{name}")),
            _ => DefId(format!("local:{}", span.lo)),
        };
        self.locals.push(LocalInfo {
            id,
            name: name.to_string(),
            kind,
            span,
            uses: 0,
            unused_fix: fix,
        });
        self.locals.len() - 1
    }

    /// What `name` already refers to, if anything: no shadowing in Writ.
    fn visible_value(&self, name: &str) -> Option<String> {
        if let Some(&i) = self.frames.iter().rev().find_map(|f| f.values.get(name)) {
            return Some(self.locals[i].kind.describe().to_string());
        }
        if let Some(entry) = self.scope.values.get(name) {
            return Some(match entry.bound {
                Bound::Item(item) => item.kind.as_str().to_string(),
                _ => "import".to_string(),
            });
        }
        self.scope.modules.get(name).map(|_| "module".to_string())
    }

    fn visible_type(&self, name: &str) -> Option<String> {
        if self.frames.iter().any(|f| f.types.contains_key(name)) {
            return Some("type parameter".to_string());
        }
        self.scope.types.get(name).map(|entry| match entry.bound {
            Bound::Item(item) => item.kind.as_str().to_string(),
            _ => "import".to_string(),
        })
    }

    fn shadowing(&mut self, name: &str, span: Span, what: &str) {
        let d = Diagnostic::error(
            codes::SHADOWING,
            span,
            format!("`{name}` shadows an existing {what} of the same name"),
        )
        .with_help(
            "Writ has no shadowing: choose a new name, or declare it with `var` and assign to it",
        );
        self.diags.push(d);
    }

    fn local_value(&self, name: &str) -> Option<usize> {
        self.frames
            .iter()
            .rev()
            .find_map(|f| f.values.get(name).copied())
    }

    fn local_type(&self, name: &str) -> Option<usize> {
        self.frames
            .iter()
            .rev()
            .find_map(|f| f.types.get(name).copied())
    }

    fn reference(&mut self, span: Span, name: &str, target: &DefId) {
        self.refs.push(Reference {
            span,
            name: name.to_string(),
            target: target.clone(),
        });
    }

    fn use_local(&mut self, index: usize, span: Span) {
        self.locals[index].uses += 1;
        let (name, id) = (
            self.locals[index].name.clone(),
            self.locals[index].id.clone(),
        );
        self.reference(span, &name, &id);
    }

    fn unknown(
        &mut self,
        code: &'static str,
        span: Span,
        message: String,
        name: &str,
        candidates: Vec<String>,
    ) {
        let suggestion = closest(name, candidates.iter().map(String::as_str));
        let d = with_suggestion(Diagnostic::error(code, span, message), span, suggestion);
        self.diags.push(d);
    }

    /// Names a "did you mean" may suggest for a value of the same case as `name`.
    fn value_candidates(&self, name: &str) -> Vec<String> {
        let upper = starts_upper(name);
        let mut out: Vec<String> = Vec::new();
        if upper {
            out.extend(self.scope.types.keys().cloned());
        } else {
            out.extend(self.frames.iter().flat_map(|f| f.values.keys().cloned()));
            out.extend(self.scope.modules.keys().cloned());
        }
        out.extend(
            self.scope
                .values
                .keys()
                .filter(|k| starts_upper(k) == upper)
                .cloned(),
        );
        out
    }

    fn type_candidates(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .frames
            .iter()
            .flat_map(|f| f.types.keys().cloned())
            .collect();
        out.extend(self.scope.types.keys().cloned());
        out
    }

    // ------------------------------------------------------------ declarations

    fn decl(&mut self, decl: &Decl) {
        match &decl.kind {
            DeclKind::Fn(f) => self.fn_sig(&f.sig, Some(&f.body)),
            DeclKind::ExternFn(sig) => self.fn_sig(sig, None),
            DeclKind::ExternType(t) => {
                self.nested_owner(t.owner.as_ref());
                self.generics_only(&t.generics, |_| {});
            }
            DeclKind::Record(r) => {
                self.nested_owner(r.owner.as_ref());
                let id = match &r.owner {
                    Some(o) => DefId(format!("{}::{}", self.me.item_id(&o.name).0, r.name.name)),
                    None => self.me.item_id(&r.name.name),
                };
                self.generics_only(&r.generics, |w| {
                    for f in &r.fields {
                        w.ty(&f.ty);
                    }
                    let saved = w.self_target.replace(id);
                    for inv in &r.invariants {
                        w.expr(inv);
                    }
                    w.self_target = saved;
                });
            }
            DeclKind::Enum(e) => {
                self.nested_owner(e.owner.as_ref());
                self.generics_only(&e.generics, |w| {
                    for v in &e.variants {
                        match &v.payload {
                            VariantPayload::Unit => {}
                            VariantPayload::Positional(ty) => w.ty(ty),
                            VariantPayload::Fields(fields) => {
                                fields.iter().for_each(|f| w.ty(&f.ty))
                            }
                        }
                    }
                })
            }
            DeclKind::TypeAlias(t) => {
                self.nested_owner(t.owner.as_ref());
                self.generics_only(&t.generics, |w| w.ty(&t.ty));
            }
            DeclKind::Const(c) => {
                self.ty(&c.ty);
                self.expr(&c.value);
            }
            DeclKind::Interface(i) => self.generics_only(&i.generics, |w| {
                // `Self`: the type implementing the interface.
                w.bind_self(i.name.span);
                for m in &i.methods {
                    w.fn_sig(m, None);
                }
            }),
            DeclKind::Impl(imp) => self.generics_only(&imp.generics, |w| {
                if let Some(iface) = &imp.interface {
                    w.ty(iface);
                }
                w.ty(&imp.target);
                // `Self`: the target type (`Env::lower` reads it so).
                w.bind_self(imp.target.span);
                for m in &imp.methods {
                    let body = (!m.external).then_some(&m.decl.body);
                    w.fn_sig(&m.decl.sig, body);
                }
            }),
            DeclKind::Test(t) => {
                self.push();
                for param in &t.params {
                    if let Param::Named { name, ty, .. } = param {
                        self.ty(ty);
                        self.bind(&name.name, name.span, LocalKind::Param);
                    }
                }
                self.block(&t.body);
                self.pop();
            }
        }
    }

    /// The owner of a nested type must be a type of this module (D033).
    fn nested_owner(&mut self, owner: Option<&Ident>) {
        let Some(owner) = owner else {
            return;
        };
        match self.me.types.get(&owner.name) {
            Some(item) => self.reference(owner.span, &owner.name, &item.id),
            None => {
                let candidates = self
                    .me
                    .types
                    .keys()
                    .filter(|k| !k.contains('.'))
                    .cloned()
                    .collect();
                let message = format!(
                    "unknown type `{}`: a nested type's owner must be declared in the same module",
                    owner.name
                );
                self.unknown(
                    codes::UNKNOWN_TYPE,
                    owner.span,
                    message,
                    &owner.name,
                    candidates,
                );
            }
        }
    }

    /// Runs `f` with the generic parameters (and their bounds) in scope.
    fn generics_only(&mut self, generics: &[GenericParam], f: impl FnOnce(&mut Self)) {
        self.push();
        for g in generics {
            self.bind_type(&g.name);
        }
        for g in generics {
            g.bounds.iter().for_each(|b| self.ty(b));
        }
        f(self);
        self.pop();
    }

    fn fn_sig(&mut self, sig: &FnSig, body: Option<&Block>) {
        let saved = self.self_target.take();
        self.generics_only(&sig.generics, |w| {
            for param in &sig.params {
                match param {
                    Param::SelfParam(span) | Param::VarSelf(span) => {
                        let kind = if matches!(param, Param::VarSelf(_)) {
                            LocalKind::VarSelf
                        } else {
                            LocalKind::SelfParam
                        };
                        let i = w.bind("self", *span, kind);
                        w.self_target = Some(w.locals[i].id.clone());
                    }
                    Param::Named { name, ty, mutable } => {
                        w.ty(ty);
                        let kind = if *mutable {
                            LocalKind::VarParam
                        } else {
                            LocalKind::Param
                        };
                        w.bind(&name.name, name.span, kind);
                    }
                }
            }
            if let Some(ret) = &sig.ret {
                w.ty(ret);
            }
            sig.requires.iter().for_each(|e| w.expr(e));
            sig.decreases.iter().for_each(|e| w.expr(e));
            if !sig.ensures.is_empty() {
                w.push();
                for builtin in ["result", "old"] {
                    w.bind(builtin, sig.name.span, LocalKind::Builtin);
                }
                sig.ensures.iter().for_each(|e| w.expr(e));
                w.pop();
            }
            if let Some(body) = body {
                w.block(body);
            }
        });
        self.self_target = saved;
    }

    // ------------------------------------------------------------ statements

    fn block(&mut self, block: &Block) {
        self.push();
        for stmt in &block.stmts {
            self.stmt(stmt);
        }
        self.pop();
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let {
                mutable,
                name,
                ty,
                value,
            } => {
                self.expr(value);
                if let Some(ty) = ty {
                    self.ty(ty);
                }
                let kind = if *mutable {
                    LocalKind::Var
                } else {
                    LocalKind::Let
                };
                self.bind(&name.name, name.span, kind);
            }
            StmtKind::Assign { target, value } => {
                self.expr(target);
                self.expr(value);
                self.captured_assignment(target);
            }
            StmtKind::Return(value) => {
                if let Some(v) = value {
                    self.expr(v);
                }
            }
            StmtKind::While {
                cond,
                invariants,
                decreases,
                body,
            } => {
                self.expr(cond);
                invariants.iter().for_each(|i| self.expr(i));
                decreases.iter().for_each(|d| self.expr(d));
                self.block(body);
            }
            StmtKind::For {
                var,
                iter,
                invariants,
                body,
            } => {
                self.expr(iter);
                self.push();
                if let Some(var) = var.as_ref().filter(|v| v.name != "_") {
                    let fix = Some("_".to_string());
                    self.bind_with_fix(&var.name, var.span, LocalKind::For, fix);
                }
                invariants.iter().for_each(|i| self.expr(i));
                self.block(body);
                self.pop();
            }
            StmtKind::Assert(e) | StmtKind::Expr(e) => self.expr(e),
            StmtKind::Break | StmtKind::Continue | StmtKind::Note(_) => {}
        }
    }

    // ------------------------------------------------------------ expressions

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Lit(_) | ExprKind::Hole(_) | ExprKind::Error => {}
            ExprKind::Name(_) | ExprKind::Field { .. } => {
                self.path_res(e);
            }
            ExprKind::SelfRef => match self.self_target.clone() {
                Some(target) => {
                    if let Some(i) = self.local_value("self") {
                        self.locals[i].uses += 1;
                    }
                    self.reference(e.span, "self", &target);
                }
                None => {
                    let d = Diagnostic::error(
                        codes::UNKNOWN_NAME,
                        e.span,
                        "`self` is only available in methods and record invariants",
                    )
                    .with_help("take the value as a parameter, or make this a method with a `self` parameter");
                    self.diags.push(d);
                }
            },
            ExprKind::List(items) => items.iter().for_each(|i| self.expr(i)),
            ExprKind::Interpolated(parts) => {
                for part in parts {
                    if let StrPart::Expr(e) = part {
                        self.expr(e);
                    }
                }
            }
            ExprKind::Unary { operand, .. } => self.expr(operand),
            ExprKind::Binary { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::Call { callee, args } => {
                self.expr(callee);
                args.iter().for_each(|a| self.expr(&a.value));
                self.call_labels(callee, args);
            }
            ExprKind::Try(inner) => self.expr(inner),
            ExprKind::Record { ctor, fields } => {
                let res = self.path_res(ctor);
                let owner = match res {
                    Res::Item(item) => Some(item),
                    _ => None,
                };
                for f in fields {
                    self.field_name(owner, &f.name);
                    self.expr(&f.value);
                }
            }
            ExprKind::With { base, fields } => {
                self.expr(base);
                fields.iter().for_each(|f| self.expr(&f.value));
            }
            ExprKind::If {
                branches,
                else_block,
            } => {
                for b in branches {
                    self.expr(&b.cond);
                    self.block(&b.body);
                }
                if let Some(e) = else_block {
                    self.block(e);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for arm in arms {
                    self.push();
                    self.pattern(&arm.pattern);
                    if let Some(guard) = &arm.guard {
                        self.expr(guard);
                    }
                    self.block(&arm.body);
                    self.pop();
                }
            }
            ExprKind::Lambda { params, ret, body } => {
                self.push();
                self.lambda_frames.push(self.frames.len() - 1);
                for p in params {
                    if let Some(ty) = &p.ty {
                        self.ty(ty);
                    }
                    self.bind(&p.name.name, p.name.span, LocalKind::LambdaParam);
                }
                if let Some(ret) = ret {
                    self.ty(ret);
                }
                self.block(body);
                self.lambda_frames.pop();
                self.pop();
            }
        }
    }

    /// E0102 for a call of a named function; a function value's parameters
    /// have no names, so calling one needs no labels. Other callees were
    /// checked by the parser.
    fn call_labels(&mut self, callee: &Expr, args: &[Arg]) {
        let ExprKind::Name(name) = &callee.kind else {
            return;
        };
        if self.local_value(name).is_some() {
            return;
        }
        if let Some(d) = crate::parser::unlabelled_args(args) {
            self.diags.push(d);
        }
    }

    /// Reports an assignment, inside a lambda, to a variable the lambda
    /// captured: lambdas capture copies, so the change would be lost (E0206).
    fn captured_assignment(&mut self, target: &Expr) {
        let mut root = target;
        while let ExprKind::Field { base, .. } = &root.kind {
            root = base;
        }
        let ExprKind::Name(name) = &root.kind else {
            return;
        };
        let Some(&lambda) = self.lambda_frames.last() else {
            return;
        };
        let defined = self
            .frames
            .iter()
            .rposition(|f| f.values.contains_key(name.as_str()));
        if defined.is_none_or(|i| i >= lambda) {
            return;
        }
        let message = format!(
            "`{name}` is captured by this lambda, which gets its own copy: assigning it changes nothing outside, and the copy starts afresh at each call"
        );
        let d = Diagnostic::error(codes::CAPTURED_ASSIGNMENT, root.span, message).with_help(
            "return the new value from the lambda instead, or keep the state in a capability (a `Clock`, a `Db` table)",
        );
        self.diags.push(d);
    }

    /// Checks a field name of a record literal or pattern against the
    /// constructor's declared fields, when they are known.
    fn field_name(&mut self, owner: Option<&'a Item>, name: &Ident) {
        let Some(owner) = owner else {
            return;
        };
        let Some(fields) = &owner.fields else {
            return;
        };
        if fields.contains(&name.name) {
            let id = DefId(format!("{}::{}", owner.id.0, name.name));
            self.reference(name.span, &name.name, &id);
            return;
        }
        let message = format!("`{}` has no field `{}`", owner.name, name.name);
        self.unknown(
            codes::UNKNOWN_NAME,
            name.span,
            message,
            &name.name,
            fields.clone(),
        );
    }

    /// Resolves a name or a dotted path. Members of values (`account.balance`)
    /// depend on types and are left to the type checker.
    fn path_res(&mut self, e: &Expr) -> Res<'a> {
        match &e.kind {
            ExprKind::Name(name) => self.name_res(name, e.span),
            ExprKind::Field { base, name } => {
                let base = self.path_res(base);
                self.member(base, name)
            }
            _ => {
                self.expr(e);
                Res::Unknown
            }
        }
    }

    fn name_res(&mut self, name: &str, span: Span) -> Res<'a> {
        if let Some(i) = self.local_value(name) {
            self.use_local(i, span);
            return Res::Local;
        }
        let entry = if starts_upper(name) {
            self.scope_value(name).or_else(|| self.scope_type(name))
        } else {
            self.scope_value(name).or_else(|| self.scope_module(name))
        };
        match entry {
            Some(entry) => self.bound(entry.bound, span, name),
            None => {
                let candidates = self.value_candidates(name);
                let message = format!("unknown name `{name}`");
                self.unknown(codes::UNKNOWN_NAME, span, message, name, candidates);
                Res::Unknown
            }
        }
    }

    fn bound(&mut self, bound: Bound<'a>, span: Span, name: &str) -> Res<'a> {
        match bound {
            Bound::Item(item) => {
                self.reference(span, name, &item.id);
                Res::Item(item)
            }
            Bound::Module(m) => {
                self.reference(span, name, &DefId(m.name.clone()));
                Res::Module(m)
            }
            Bound::Unknown => Res::Unknown,
        }
    }

    /// `module.item`, `module.sub`, or `Enum.Variant`.
    fn member(&mut self, base: Res<'a>, name: &Ident) -> Res<'a> {
        match base {
            Res::Module(m) => self.module_member(m, name, codes::UNKNOWN_NAME, false),
            Res::Item(item) if item.kind == ItemKind::Enum && starts_upper(&name.name) => {
                // An enum may own nested types too (`Data.Entry`); variants come first.
                let nested = self
                    .all
                    .get(&item.module)
                    .is_some_and(|m| m.types.contains_key(&nested_key(&item.name, &name.name)));
                let variant = self
                    .all
                    .get(&item.module)
                    .and_then(|m| m.variants.get(&item.name))
                    .is_some_and(|vs| vs.iter().any(|v| v.name == name.name));
                if nested && !variant {
                    self.nested_member(item, name)
                } else {
                    self.variant(item, name)
                }
            }
            Res::Item(item) if starts_upper(&name.name) => self.nested_member(item, name),
            _ => Res::Unknown,
        }
    }

    fn module_member(
        &mut self,
        m: &'a ModuleItems,
        name: &Ident,
        code: &'static str,
        want_type: bool,
    ) -> Res<'a> {
        let found = if want_type {
            m.types.get(&name.name)
        } else {
            m.values.get(&name.name).or_else(|| m.types.get(&name.name))
        };
        if let Some(item) = found {
            if !item.public && m.name != self.me.name {
                self.diags.push(scope::private_item(m, name));
                return Res::Unknown;
            }
            self.reference(name.span, &name.name, &item.id);
            return Res::Item(item);
        }
        let sub = format!("{}.{}", m.name, name.name);
        if !want_type && let Some(sub) = self.all.get(&sub) {
            self.reference(name.span, &name.name, &DefId(sub.name.clone()));
            return Res::Module(sub);
        }
        if m.parse_ok {
            let mut d = scope::missing_item(m, name, self.me);
            d.code = code;
            self.diags.push(d);
        }
        Res::Unknown
    }

    /// `Net.Response` or `Fs.Error` in an expression: a type nested in `owner`.
    fn nested_member(&mut self, owner: &'a Item, name: &Ident) -> Res<'a> {
        let Some(module) = self.all.get(&owner.module) else {
            return Res::Unknown;
        };
        match module.types.get(&nested_key(&owner.name, &name.name)) {
            Some(found) => {
                self.reference(name.span, &name.name, &found.id);
                Res::Item(found)
            }
            None => Res::Unknown,
        }
    }

    fn variant(&mut self, enum_item: &'a Item, name: &Ident) -> Res<'a> {
        let Some(module) = self.all.get(&enum_item.module) else {
            return Res::Unknown;
        };
        let Some(variants) = module.variants.get(&enum_item.name) else {
            return Res::Unknown;
        };
        if let Some(v) = variants.iter().find(|v| v.name == name.name) {
            self.reference(name.span, &name.name, &v.id);
            return Res::Item(v);
        }
        if module.parse_ok {
            let candidates = variants.iter().map(|v| v.name.clone()).collect();
            let message = format!("enum `{}` has no variant `{}`", enum_item.name, name.name);
            self.unknown(
                codes::UNKNOWN_NAME,
                name.span,
                message,
                &name.name,
                candidates,
            );
        }
        Res::Unknown
    }

    // ------------------------------------------------------------ patterns

    fn pattern(&mut self, p: &Pattern) {
        match &p.kind {
            PatternKind::Wildcard | PatternKind::Lit { .. } | PatternKind::Error => {}
            PatternKind::Binding(name) => {
                self.bind_with_fix(name, p.span, LocalKind::Pattern, Some("_".to_string()));
            }
            PatternKind::Ctor { path, payload } => {
                let owner = self.ctor_path(path);
                match payload {
                    CtorPayload::None => {}
                    CtorPayload::Positional(inner) => self.pattern(inner),
                    CtorPayload::Fields { fields, .. } => {
                        for f in fields {
                            self.field_name(owner, &f.name);
                            match &f.pattern.kind {
                                // `{ limit }` binds `limit`; silence it with `{ limit: _ }`.
                                PatternKind::Binding(n) if f.pattern.span == f.name.span => {
                                    let fix = Some(format!("{n}: _"));
                                    self.bind_with_fix(n, f.pattern.span, LocalKind::Pattern, fix);
                                }
                                _ => self.pattern(&f.pattern),
                            }
                        }
                    }
                }
            }
        }
    }

    /// `Some`, `Option.Some`, `bank.Account`, `bank.WithdrawError.Frozen`.
    fn ctor_path(&mut self, path: &[Ident]) -> Option<&'a Item> {
        let (module, start) = self.module_prefix(path)?;
        let head = path.get(start)?;
        let mut item = match module {
            Some(m) => match self.module_member(m, head, codes::UNKNOWN_NAME, false) {
                Res::Item(item) => item,
                _ => return None,
            },
            None if start + 1 == path.len() => self.lone_ctor(head)?,
            None => match self.name_res(&head.name, head.span) {
                Res::Item(item) => item,
                _ => return None,
            },
        };
        for seg in &path[start + 1..] {
            match self.member(Res::Item(item), seg) {
                Res::Item(next) => item = next,
                _ => return None,
            }
        }
        Some(item)
    }

    /// An unqualified constructor in a pattern. Besides the names in scope, the
    /// variants of every enum in scope are candidates (Q10), so `case Frozen`
    /// works for an imported `WithdrawError` without qualification.
    fn lone_ctor(&mut self, name: &Ident) -> Option<&'a Item> {
        let direct = self
            .scope_value(&name.name)
            .or_else(|| self.scope_type(&name.name));
        // A type that builds nothing (`Bool`, `Int`) yields to a variant of the
        // same name in a visible enum: `case Bool(b)` on a `Data`.
        let constructs = |e: &Bound| matches!(e, Bound::Item(i) if matches!(i.kind, ItemKind::Variant | ItemKind::Record));
        if let Some(entry) = direct
            && (constructs(&entry.bound) || self.enum_variants_named(&name.name).is_empty())
        {
            return match self.bound(entry.bound, name.span, &name.name) {
                Res::Item(item) => Some(item),
                _ => None,
            };
        }
        let found = self.enum_variants_named(&name.name);
        self.pick_variant(name, found)
    }

    /// The variants named `name` of the enums in scope, and of the enums
    /// nested in types in scope (`Fs.Error` once `Fs` is imported, Q10), with
    /// how each is in scope.
    fn enum_variants_named(&self, name: &str) -> Vec<(&'a Item, Origin)> {
        let mut found: Vec<(&'a Item, Origin)> = Vec::new();
        for entry in self.scope.types.values() {
            let Bound::Item(e) = entry.bound else {
                continue;
            };
            let Some(module) = self.all.get(&e.module) else {
                continue;
            };
            let nested = format!("{}.", e.name);
            for (owner, variants) in &module.variants {
                let mine =
                    (e.kind == ItemKind::Enum && *owner == e.name) || owner.starts_with(&nested);
                if !mine {
                    continue;
                }
                if let Some(v) = variants.iter().find(|v| v.name == name)
                    && !found.iter().any(|(f, _)| f.id == v.id)
                {
                    found.push((v, entry.origin));
                }
            }
        }
        found
    }

    fn pick_variant(&mut self, name: &Ident, found: Vec<(&'a Item, Origin)>) -> Option<&'a Item> {
        match found.as_slice() {
            [(v, origin)] => {
                let (v, origin) = (*v, *origin);
                self.mark(origin);
                self.reference(name.span, &name.name, &v.id);
                Some(v)
            }
            [] => {
                let candidates = self.value_candidates(&name.name);
                let message = format!("unknown constructor `{}`", name.name);
                self.unknown(
                    codes::UNKNOWN_NAME,
                    name.span,
                    message,
                    &name.name,
                    candidates,
                );
                None
            }
            many => {
                let mut owners: Vec<&str> = many.iter().map(|(v, _)| v.id.0.as_str()).collect();
                owners.sort_unstable();
                let d = Diagnostic::error(
                    codes::IMPORT_CONFLICT,
                    name.span,
                    format!("`{}` is a variant of several enums in scope", name.name),
                )
                .with_help(format!(
                    "qualify it with its enum: candidates are {}",
                    owners.join(", ")
                ));
                self.diags.push(d);
                None
            }
        }
    }

    /// Resolves the lower-case module segments at the start of a path. Returns
    /// the module (if any) and the index of the first remaining segment, or
    /// `None` if the prefix is unknown (already reported).
    fn module_prefix(&mut self, path: &[Ident]) -> Option<(Option<&'a ModuleItems>, usize)> {
        let mut module: Option<&'a ModuleItems> = None;
        let mut i = 0;
        while i + 1 < path.len() && !starts_upper(&path[i].name) {
            let seg = &path[i];
            let next = match module {
                None => match self.scope_module(&seg.name).map(|e| e.bound) {
                    Some(Bound::Module(m)) => {
                        self.reference(seg.span, &seg.name, &DefId(m.name.clone()));
                        m
                    }
                    Some(_) => return None,
                    None => {
                        self.unknown_module(seg.span, &seg.name);
                        return None;
                    }
                },
                Some(m) => {
                    let full = format!("{}.{}", m.name, seg.name);
                    match self.all.get(&full) {
                        Some(sub) => sub,
                        None => {
                            self.unknown_module(seg.span, &full);
                            return None;
                        }
                    }
                }
            };
            module = Some(next);
            i += 1;
        }
        Some((module, i))
    }

    fn unknown_module(&mut self, span: Span, name: &str) {
        let candidates: Vec<String> = self.scope.modules.keys().cloned().collect();
        let message = format!("unknown module `{name}`");
        self.unknown(codes::UNKNOWN_MODULE, span, message, name, candidates);
    }

    // ------------------------------------------------------------ types

    fn ty(&mut self, t: &Type) {
        match &t.kind {
            TypeKind::Named { path, args } => {
                self.type_path(path);
                args.iter().for_each(|a| self.ty(a));
            }
            TypeKind::Fn { params, ret } => {
                params.iter().for_each(|p| self.ty(p));
                self.ty(ret);
            }
            TypeKind::Refined { base, refinement } => {
                self.ty(base);
                self.refinement(refinement);
            }
            TypeKind::Error => {}
        }
    }

    /// Resolves a type path: module prefix, type, then at most one nested
    /// type (`Db.Write`, D033).
    fn type_path(&mut self, path: &[Ident]) {
        let Some((module, start)) = self.module_prefix(path) else {
            return;
        };
        let Some(head) = path.get(start) else {
            return;
        };
        let item = match module {
            Some(m) => match self.module_member(m, head, codes::UNKNOWN_TYPE, true) {
                Res::Item(item) => Some(item),
                _ => None,
            },
            None => self.plain_type(head),
        };
        let (Some(owner), Some(nested)) = (item, path.get(start + 1)) else {
            return;
        };
        let Some(module) = self.all.get(&owner.module) else {
            return;
        };
        if let Some(found) = module.types.get(&nested_key(&owner.name, &nested.name)) {
            self.reference(nested.span, &nested.name, &found.id);
        } else if module.parse_ok {
            let prefix = format!("{}.", owner.name);
            let candidates = module
                .types
                .keys()
                .filter_map(|k| k.strip_prefix(&prefix).map(String::from))
                .collect();
            let message = format!("type `{}` has no nested type `{}`", owner.name, nested.name);
            self.unknown(
                codes::UNKNOWN_TYPE,
                nested.span,
                message,
                &nested.name,
                candidates,
            );
        }
        if let Some(extra) = path.get(start + 2) {
            let d = Diagnostic::error(
                codes::UNKNOWN_TYPE,
                extra.span,
                "types nest one level only: `Owner.Name`",
            );
            self.diags.push(d);
        }
    }

    /// A type named without a module prefix: a type parameter or a type in scope.
    fn plain_type(&mut self, head: &Ident) -> Option<&'a Item> {
        if let Some(i) = self.local_type(&head.name) {
            self.use_local(i, head.span);
            return None;
        }
        match self.scope_type(&head.name) {
            Some(entry) => match self.bound(entry.bound, head.span, &head.name) {
                Res::Item(item) => Some(item),
                _ => None,
            },
            None => {
                let candidates = self.type_candidates();
                let message = format!("unknown type `{}`", head.name);
                self.unknown(
                    codes::UNKNOWN_TYPE,
                    head.span,
                    message,
                    &head.name,
                    candidates,
                );
                None
            }
        }
    }

    fn refinement(&mut self, r: &Refinement) {
        match &r.kind {
            RefinementKind::Compare { value, .. } => self.expr(value),
            RefinementKind::Range { lo, hi } => {
                self.expr(lo);
                self.expr(hi);
            }
            RefinementKind::Predicate { name, args } => {
                self.name_res(&name.name, name.span);
                args.iter().for_each(|a| self.expr(&a.value));
            }
            RefinementKind::Not(inner) => self.refinement(inner),
            RefinementKind::All(items) | RefinementKind::Any(items) => {
                items.iter().for_each(|i| self.refinement(i));
            }
        }
    }
}

/// The span of a whole `use` line, including its line break, so that removing
/// it leaves no blank line behind.
fn line_span(src: &str, span: Span) -> Span {
    let rest = &src[span.hi..];
    let hi = match rest.find('\n') {
        Some(i) if rest[..i].trim().is_empty() => span.hi + i + 1,
        _ => span.hi,
    };
    Span::new(span.lo, hi)
}
