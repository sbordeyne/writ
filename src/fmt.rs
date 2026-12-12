//! Canonical formatter: AST -> text. The output is the one canonical spelling of
//! a program (see GRAMMAR.md section 6). It never looks at the original source.

use crate::ast::*;
use crate::token::{escape, quote};

pub fn format_module(module: &Module) -> String {
    let mut p = Printer::default();
    let mut uses: Vec<&Use> = module.uses.iter().collect();
    uses.sort_by_key(|u| use_key(u));
    uses.dedup_by_key(|u| use_key(u));
    for u in &uses {
        p.w("use ");
        p.w(&path_text(&u.path));
        if let Some(alias) = &u.alias {
            p.w(" as ");
            p.w(&alias.name);
        }
        p.nl();
    }
    for (i, decl) in module.decls.iter().enumerate() {
        if i > 0 || !uses.is_empty() {
            p.blank();
        }
        p.decl(decl);
    }
    p.out
}

/// A function signature and its clauses, as `writ fmt` prints them.
pub fn format_fn_sig(sig: &FnSig) -> String {
    let mut p = Printer::default();
    p.fn_sig(sig);
    p.out
}

fn use_key(u: &Use) -> String {
    let mut key = path_text(&u.path);
    if let Some(alias) = &u.alias {
        key.push_str(" as ");
        key.push_str(&alias.name);
    }
    key
}

fn path_text(path: &[Ident]) -> String {
    path.iter()
        .map(|i| i.name.as_str())
        .collect::<Vec<_>>()
        .join(".")
}

#[derive(Default)]
struct Printer {
    out: String,
    indent: usize,
    at_line_start: bool,
    /// Set inside `f"..."` holes, which cannot span lines, and in probes.
    flat: bool,
}

impl Printer {
    fn w(&mut self, s: &str) {
        if self.at_line_start || self.out.is_empty() {
            for _ in 0..self.indent {
                self.out.push_str("    ");
            }
            self.at_line_start = false;
        }
        self.out.push_str(s);
    }

    /// Whether something `width` wide, starting at the cursor, goes past the
    /// line width and must be wrapped (Q1, D036).
    fn too_wide(&self, width: usize) -> bool {
        !self.flat && self.column() + width > LINE_WIDTH
    }

    /// `too_wide`, for a list of `items` (nothing to wrap when empty).
    fn wraps<T>(&self, items: &[T], width: usize) -> bool {
        !items.is_empty() && self.too_wide(width)
    }

    /// The column the next character goes to.
    fn column(&self) -> usize {
        if self.at_line_start || self.out.is_empty() {
            return self.indent * 4;
        }
        let line = self.out.rsplit('\n').next().unwrap_or("");
        line.chars().count()
    }

    fn nl(&mut self) {
        self.out.push('\n');
        self.at_line_start = true;
    }

    fn blank(&mut self) {
        self.out.push('\n');
        self.at_line_start = true;
    }

    // ------------------------------------------------------------ declarations

    fn decl(&mut self, decl: &Decl) {
        let vis = if decl.public { "pub " } else { "" };
        match &decl.kind {
            DeclKind::Fn(f) => {
                self.w(vis);
                self.fn_decl(f);
            }
            DeclKind::ExternFn(sig) => {
                self.w(vis);
                self.w("extern ");
                self.fn_sig(sig);
            }
            DeclKind::ExternType(t) => {
                self.w(vis);
                self.w("extern type ");
                self.type_decl_name(t.owner.as_ref(), &t.name);
                self.generics(&t.generics);
                self.nl();
                self.trailing_intent(t.intent.as_ref());
            }
            DeclKind::Record(r) => {
                self.w(vis);
                self.w("record ");
                self.type_decl_name(r.owner.as_ref(), &r.name);
                self.generics(&r.generics);
                self.nl();
                self.indent += 1;
                if let Some(intent) = &r.intent {
                    self.intent_line(intent);
                }
                for field in &r.fields {
                    for a in &field.attributes {
                        self.attribute(a);
                        self.nl();
                    }
                    self.field_decl(field);
                    self.nl();
                }
                for inv in &r.invariants {
                    self.w("invariant ");
                    self.expr(inv, 0);
                    self.nl();
                }
                self.indent -= 1;
                self.end(&r.name.name);
            }
            DeclKind::Enum(e) => {
                self.w(vis);
                self.w("enum ");
                self.type_decl_name(e.owner.as_ref(), &e.name);
                self.generics(&e.generics);
                self.nl();
                self.indent += 1;
                if let Some(intent) = &e.intent {
                    self.intent_line(intent);
                }
                for v in &e.variants {
                    self.w(&v.name.name);
                    match &v.payload {
                        VariantPayload::Unit => {}
                        VariantPayload::Positional(ty) => {
                            self.w("(");
                            self.ty(ty);
                            self.w(")");
                        }
                        VariantPayload::Fields(fields) => {
                            self.w(" { ");
                            for (i, f) in fields.iter().enumerate() {
                                if i > 0 {
                                    self.w(", ");
                                }
                                self.field_decl(f);
                            }
                            self.w(" }");
                        }
                    }
                    self.nl();
                }
                self.indent -= 1;
                self.end(&e.name.name);
            }
            DeclKind::TypeAlias(t) => {
                self.w(vis);
                self.w("type ");
                self.type_decl_name(t.owner.as_ref(), &t.name);
                self.generics(&t.generics);
                self.w(" = ");
                self.ty(&t.ty);
                self.nl();
                self.trailing_intent(t.intent.as_ref());
            }
            DeclKind::Const(c) => {
                self.w(vis);
                self.w("const ");
                self.w(&c.name.name);
                self.w(": ");
                self.ty(&c.ty);
                self.w(" = ");
                self.expr(&c.value, 0);
                self.nl();
                self.trailing_intent(c.intent.as_ref());
            }
            DeclKind::Interface(i) => {
                self.w(vis);
                self.w("interface ");
                self.w(&i.name.name);
                self.generics(&i.generics);
                self.nl();
                self.indent += 1;
                if let Some(intent) = &i.intent {
                    self.intent_line(intent);
                }
                for (n, sig) in i.methods.iter().enumerate() {
                    if n > 0 || i.intent.is_some() {
                        self.blank();
                    }
                    self.fn_sig(sig);
                }
                self.indent -= 1;
                self.end(&i.name.name);
            }
            DeclKind::Impl(imp) => {
                self.w("impl");
                self.generics(&imp.generics);
                self.w(" ");
                if let Some(iface) = &imp.interface {
                    self.ty(iface);
                    self.w(" for ");
                }
                self.ty(&imp.target);
                self.nl();
                self.indent += 1;
                for (n, m) in imp.methods.iter().enumerate() {
                    if n > 0 {
                        self.blank();
                    }
                    if m.public {
                        self.w("pub ");
                    }
                    if m.external {
                        self.w("extern ");
                        self.fn_sig(&m.decl.sig);
                    } else {
                        self.fn_decl(&m.decl);
                    }
                }
                self.indent -= 1;
                self.end("impl");
            }
            DeclKind::Test(t) => {
                self.w("test ");
                self.w(&quote(&t.name));
                if !t.params.is_empty() {
                    self.list(&t.params, false, |p, param| p.param(param));
                }
                self.w(" do");
                self.nl();
                self.block(&t.body);
                self.end("test");
            }
        }
    }

    fn type_decl_name(&mut self, owner: Option<&Ident>, name: &Ident) {
        if let Some(owner) = owner {
            self.w(&owner.name);
            self.w(".");
        }
        self.w(&name.name);
    }

    fn end(&mut self, label: &str) {
        self.w("end ");
        self.w(label);
        self.nl();
    }

    fn intent_line(&mut self, intent: &Intent) {
        self.w("intent ");
        self.w(&quote(&intent.text));
        self.nl();
    }

    fn trailing_intent(&mut self, intent: Option<&Intent>) {
        if let Some(intent) = intent {
            self.indent += 1;
            self.intent_line(intent);
            self.indent -= 1;
        }
    }

    fn field_decl(&mut self, f: &FieldDecl) {
        self.w(&f.name.name);
        self.w(": ");
        self.ty(&f.ty);
    }

    fn generics(&mut self, generics: &[GenericParam]) {
        if generics.is_empty() {
            return;
        }
        self.w("<");
        for (i, g) in generics.iter().enumerate() {
            if i > 0 {
                self.w(", ");
            }
            self.w(&g.name.name);
            for (j, bound) in g.bounds.iter().enumerate() {
                self.w(if j == 0 { ": " } else { " + " });
                self.ty(bound);
            }
        }
        self.w(">");
    }

    /// Signature line plus one clause per line; leaves the cursor at a line start.
    fn fn_sig(&mut self, sig: &FnSig) {
        let wrap = self.wraps(&sig.params, first_line_width(|p| p.fn_header(sig, false)));
        self.fn_header(sig, wrap);
        self.nl();
        self.indent += 1;
        for e in &sig.requires {
            self.w("requires ");
            self.expr(e, 0);
            self.nl();
        }
        for e in &sig.ensures {
            self.w("ensures ");
            self.expr(e, 0);
            self.nl();
        }
        if let Some(e) = &sig.decreases {
            self.w("decreases ");
            self.expr(e, 0);
            self.nl();
        }
        if let Some(intent) = &sig.intent {
            self.intent_line(intent);
        }
        self.indent -= 1;
    }

    /// `fn name<G>(params) -> Ret`, with one parameter per line when `wrap`.
    fn fn_header(&mut self, sig: &FnSig, wrap: bool) {
        self.w("fn ");
        self.w(&sig.name.name);
        self.generics(&sig.generics);
        self.list(&sig.params, wrap, |p, param| p.param(param));
        if let Some(ret) = &sig.ret {
            self.w(" -> ");
            self.ty(ret);
        }
    }

    fn param(&mut self, param: &Param) {
        match param {
            Param::SelfParam(_) => self.w("self"),
            Param::VarSelf(_) => self.w("var self"),
            Param::Named { name, ty, mutable } => {
                if *mutable {
                    self.w("var ");
                }
                self.w(&name.name);
                self.w(": ");
                self.ty(ty);
            }
        }
    }

    /// `(a, b)` on one line, or one item per line when `wrap` (Q1, D036).
    fn list<T>(&mut self, items: &[T], wrap: bool, mut item: impl FnMut(&mut Self, &T)) {
        self.w("(");
        if wrap {
            self.nl();
            self.indent += 1;
        }
        for (i, it) in items.iter().enumerate() {
            if i > 0 && !wrap {
                self.w(", ");
            }
            item(self, it);
            if wrap {
                if i + 1 < items.len() {
                    self.w(",");
                }
                self.nl();
            }
        }
        if wrap {
            self.indent -= 1;
        }
        self.w(")");
    }

    fn fn_decl(&mut self, f: &FnDecl) {
        self.fn_sig(&f.sig);
        self.w("do");
        self.nl();
        self.block(&f.body);
        self.end(&f.sig.name.name);
    }

    // ------------------------------------------------------------ blocks & statements

    /// Statements one per line, indented one level; leaves the cursor at a line start.
    fn block(&mut self, block: &Block) {
        self.indent += 1;
        for stmt in &block.stmts {
            self.stmt(stmt);
            self.nl();
        }
        self.indent -= 1;
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let {
                mutable,
                name,
                ty,
                value,
            } => {
                self.w(if *mutable { "var " } else { "let " });
                self.w(&name.name);
                if let Some(ty) = ty {
                    self.w(": ");
                    self.ty(ty);
                }
                self.w(" = ");
                self.expr(value, 0);
            }
            StmtKind::Assign { target, value } => {
                self.expr(target, 0);
                self.w(" = ");
                self.expr(value, 0);
            }
            StmtKind::Return(value) => {
                self.w("return");
                if let Some(v) = value {
                    self.w(" ");
                    self.expr(v, 0);
                }
            }
            StmtKind::Break => self.w("break"),
            StmtKind::Continue => self.w("continue"),
            StmtKind::While {
                cond,
                invariants,
                decreases,
                body,
            } => {
                self.w("while ");
                self.expr(cond, 0);
                self.loop_do(invariants, decreases.as_ref());
                self.block(body);
                self.w("end while");
            }
            StmtKind::For {
                var,
                iter,
                invariants,
                body,
            } => {
                self.w("for ");
                self.w(var.as_ref().map_or(ERROR, |v| v.name.as_str()));
                self.w(" in ");
                self.expr(iter, 0);
                self.loop_do(invariants, None);
                self.block(body);
                self.w("end for");
            }
            StmtKind::Assert(e) => {
                self.w("assert ");
                self.expr(e, 0);
            }
            StmtKind::Note(text) => {
                self.w("note ");
                self.w(&quote(text));
            }
            StmtKind::Expr(e) => self.expr(e, 0),
        }
    }

    /// ` do` after a loop header, or one `invariant` per line then `do` alone.
    fn loop_do(&mut self, invariants: &[Expr], decreases: Option<&Expr>) {
        if invariants.is_empty() && decreases.is_none() {
            self.w(" do");
            self.nl();
            return;
        }
        self.nl();
        self.indent += 1;
        for inv in invariants {
            self.w("invariant ");
            self.expr(inv, 0);
            self.nl();
        }
        if let Some(e) = decreases {
            self.w("decreases ");
            self.expr(e, 0);
            self.nl();
        }
        self.indent -= 1;
        self.w("do");
        self.nl();
    }

    // ------------------------------------------------------------ expressions

    /// Prints `e`, parenthesised if its precedence is below `min`.
    fn expr(&mut self, e: &Expr, min: u8) {
        if let ExprKind::Binary { op, .. } = &e.kind
            && chain_class(*op).is_some()
            && !self.flat
            && self.too_wide(first_line_width(|p| p.expr(e, min)))
        {
            self.chain(e, *op);
            return;
        }
        let parens = precedence(e) < min;
        if parens {
            self.w("(");
        }
        self.expr_inner(e);
        if parens {
            self.w(")");
        }
    }

    fn expr_inner(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Lit(lit) => self.lit(lit),
            ExprKind::Name(n) => self.w(n),
            ExprKind::SelfRef => self.w("self"),
            ExprKind::Hole(None) => self.w("?"),
            ExprKind::Error => self.w(ERROR),
            ExprKind::Interpolated(parts) => {
                self.w("f\"");
                for part in parts {
                    match part {
                        StrPart::Text(t) => self.w(&escape(t, true)),
                        StrPart::Expr(e) => {
                            self.w("{");
                            let flat = std::mem::replace(&mut self.flat, true);
                            self.expr(e, 0);
                            self.flat = flat;
                            self.w("}");
                        }
                    }
                }
                self.w("\"");
            }
            ExprKind::Hole(Some(name)) => {
                self.w("?");
                self.w(name);
            }
            ExprKind::List(items) => {
                let wrap = self.wraps(items, first_line_width(|p| p.list_items(items, false)));
                self.list_items(items, wrap);
            }
            ExprKind::Unary { op, operand } => match op {
                UnaryOp::Neg => {
                    self.w("-");
                    self.expr(operand, 8);
                }
                UnaryOp::Not => {
                    self.w("not ");
                    self.expr(operand, 3);
                }
            },
            ExprKind::Binary { op, lhs, rhs } => self.binary(*op, lhs, rhs),
            ExprKind::Call { callee, args } => {
                let wrap = self.wraps(
                    args,
                    first_line_width(|p| {
                        p.expr(callee, 9);
                        p.args_with(args, false);
                    }),
                );
                self.expr(callee, 9);
                self.args_with(args, wrap);
            }
            ExprKind::Field { base, name } => {
                self.expr(base, 9);
                self.w(".");
                self.w(&name.name);
            }
            ExprKind::Try(inner) => {
                self.expr(inner, 9);
                self.w("?");
            }
            ExprKind::Record { ctor, fields } => {
                let wrap = self.too_wide(first_line_width(|p| {
                    p.expr(ctor, 9);
                    p.w(" ");
                    p.field_inits(fields, false);
                }));
                self.expr(ctor, 9);
                self.w(" ");
                self.field_inits(fields, wrap);
            }
            ExprKind::With { base, fields } => {
                let wrap = self.too_wide(first_line_width(|p| {
                    p.expr(base, 9);
                    p.w(" with ");
                    p.field_inits(fields, false);
                }));
                self.expr(base, 9);
                self.w(" with ");
                self.field_inits(fields, wrap);
            }
            ExprKind::If {
                branches,
                else_block,
            } => self.if_expr(branches, else_block.as_ref()),
            ExprKind::Match { scrutinee, arms } => {
                self.w("match ");
                self.expr(scrutinee, 0);
                self.nl();
                for arm in arms {
                    self.w("case ");
                    self.pattern(&arm.pattern);
                    if let Some(guard) = &arm.guard {
                        self.w(" if ");
                        self.expr(guard, 0);
                    }
                    self.w(" then");
                    self.nl();
                    self.block(&arm.body);
                }
                self.w("end match");
            }
            ExprKind::Lambda { params, ret, body } => {
                self.w("fn(");
                for (i, param) in params.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    self.w(&param.name.name);
                    if let Some(ty) = &param.ty {
                        self.w(": ");
                        self.ty(ty);
                    }
                }
                self.w(")");
                if let Some(ret) = ret {
                    self.w(" -> ");
                    self.ty(ret);
                }
                match single_simple_expr(body) {
                    Some(e) if fits_inline(|p| p.expr(e, 0)) => {
                        self.w(" do ");
                        self.expr(e, 0);
                        self.w(" end fn");
                    }
                    _ => {
                        self.w(" do");
                        self.nl();
                        self.block(body);
                        self.w("end fn");
                    }
                }
            }
        }
    }

    fn binary(&mut self, op: BinOp, lhs: &Expr, rhs: &Expr) {
        let p = op.precedence();
        match op {
            BinOp::Implies => {
                self.expr(lhs, p + 1);
                self.w(" => ");
                self.expr(rhs, p);
            }
            BinOp::And | BinOp::Or => {
                self.logic_operand(lhs, op, true);
                self.w(" ");
                self.w(op.as_str());
                self.w(" ");
                self.logic_operand(rhs, op, false);
            }
            BinOp::Range => {
                self.expr(lhs, p + 1);
                self.w("..");
                self.expr(rhs, p + 1);
            }
            _ if op.is_comparison() => {
                self.expr(lhs, p + 1);
                self.w(" ");
                self.w(op.as_str());
                self.w(" ");
                self.expr(rhs, p + 1);
            }
            _ => {
                self.expr(lhs, p);
                self.w(" ");
                self.w(op.as_str());
                self.w(" ");
                self.expr(rhs, p + 1);
            }
        }
    }

    /// A long `and`, `or` or `+`/`-` chain, in parentheses with one operand
    /// per line, each after its operator (D176).
    fn chain(&mut self, e: &Expr, op: BinOp) {
        let class = chain_class(op);
        let mut rest: Vec<(BinOp, &Expr)> = Vec::new();
        let mut first = e;
        while let ExprKind::Binary { op: o, lhs, rhs } = &first.kind
            && chain_class(*o) == class
            && (class != Some(0) || *o == op)
        {
            rest.push((*o, rhs));
            first = lhs;
        }
        rest.reverse();
        let logic = matches!(op, BinOp::And | BinOp::Or);
        let p = op.precedence();
        self.w("(");
        self.nl();
        self.indent += 1;
        if logic {
            self.logic_operand(first, op, false);
        } else {
            self.expr(first, p);
        }
        for (o, operand) in rest {
            self.nl();
            self.w(o.as_str());
            self.w(" ");
            if logic {
                self.logic_operand(operand, op, false);
            } else {
                self.expr(operand, p + 1);
            }
        }
        self.nl();
        self.indent -= 1;
        self.w(")");
    }

    /// `and`/`or` chains are left-associative and never mixed: a nested chain
    /// is printed bare only as the left operand of the same operator.
    fn logic_operand(&mut self, e: &Expr, parent: BinOp, is_left: bool) {
        if let ExprKind::Binary { op, .. } = &e.kind
            && matches!(op, BinOp::And | BinOp::Or)
        {
            if is_left && *op == parent {
                self.expr_inner(e);
            } else if !self.flat
                && self.too_wide(first_line_width(|p| {
                    p.w("(");
                    p.expr_inner(e);
                    p.w(")");
                }))
            {
                self.chain(e, *op);
            } else {
                self.w("(");
                self.expr_inner(e);
                self.w(")");
            }
            return;
        }
        self.expr(e, 3);
    }

    /// `[a, b]` on one line, or one item per line when `wrap`.
    fn list_items(&mut self, items: &[Expr], wrap: bool) {
        self.w("[");
        if wrap {
            self.nl();
            self.indent += 1;
        }
        for (i, item) in items.iter().enumerate() {
            if i > 0 && !wrap {
                self.w(", ");
            }
            self.expr(item, 0);
            if wrap {
                if i + 1 < items.len() {
                    self.w(",");
                }
                self.nl();
            }
        }
        if wrap {
            self.indent -= 1;
        }
        self.w("]");
    }

    fn args(&mut self, args: &[Arg]) {
        self.args_with(args, false);
    }

    fn args_with(&mut self, args: &[Arg], wrap: bool) {
        self.list(args, wrap, |p, arg| {
            if let Some(label) = &arg.label {
                p.w(&label.name);
                p.w(": ");
            }
            p.expr(&arg.value, 0);
        });
    }

    /// `{ a: 1, b }` on one line, or one field per line when `wrap` (D036).
    fn field_inits(&mut self, fields: &[FieldInit], wrap: bool) {
        if fields.is_empty() {
            self.w("{}");
            return;
        }
        self.w(if wrap { "{" } else { "{ " });
        if wrap {
            self.nl();
            self.indent += 1;
        }
        for (i, f) in fields.iter().enumerate() {
            if i > 0 && !wrap {
                self.w(", ");
            }
            self.w(&f.name.name);
            let shorthand = matches!(&f.value.kind, ExprKind::Name(n) if *n == f.name.name);
            if !shorthand {
                self.w(": ");
                self.expr(&f.value, 0);
            }
            if wrap {
                if i + 1 < fields.len() {
                    self.w(",");
                }
                self.nl();
            }
        }
        if wrap {
            self.indent -= 1;
            self.w("}");
        } else {
            self.w(" }");
        }
    }

    fn if_expr(&mut self, branches: &[IfBranch], else_block: Option<&Block>) {
        let simple = branches
            .iter()
            .all(|b| is_simple(&b.cond) && single_simple_expr(&b.body).is_some())
            && else_block.is_none_or(|e| single_simple_expr(e).is_some());
        if simple && fits_inline(|p| p.if_inline(branches, else_block)) {
            self.if_inline(branches, else_block);
            return;
        }
        for (i, b) in branches.iter().enumerate() {
            if i > 0 {
                self.w("else ");
            }
            self.w("if ");
            self.expr(&b.cond, 0);
            self.w(" then");
            self.nl();
            self.block(&b.body);
        }
        if let Some(e) = else_block {
            self.w("else");
            self.nl();
            self.block(e);
        }
        self.w("end if");
    }

    /// One-line form; only called when every branch is a single simple expression.
    fn if_inline(&mut self, branches: &[IfBranch], else_block: Option<&Block>) {
        for (i, b) in branches.iter().enumerate() {
            if i > 0 {
                self.w(" else ");
            }
            self.w("if ");
            self.expr(&b.cond, 0);
            self.w(" then ");
            self.expr(single_simple_expr(&b.body).expect("checked by caller"), 0);
        }
        if let Some(e) = else_block {
            self.w(" else ");
            self.expr(single_simple_expr(e).expect("checked by caller"), 0);
        }
        self.w(" end if");
    }

    fn attribute(&mut self, a: &Attribute) {
        self.w("@");
        self.w(&a.name.name);
        self.w("(");
        for (i, arg) in a.args.iter().enumerate() {
            if i > 0 {
                self.w(", ");
            }
            self.w(&arg.label.name);
            self.w(": ");
            self.lit(&arg.value);
        }
        self.w(")");
    }

    fn lit(&mut self, lit: &Lit) {
        match lit {
            Lit::Int(t) | Lit::Float(t) => self.w(t),
            Lit::Str(s) => self.w(&quote(s)),
            Lit::Bool(b) => self.w(if *b { "true" } else { "false" }),
        }
    }

    // ------------------------------------------------------------ types & patterns

    fn ty(&mut self, ty: &Type) {
        match &ty.kind {
            TypeKind::Named { path, args } => {
                self.w(&path_text(path));
                if !args.is_empty() {
                    self.w("<");
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 {
                            self.w(", ");
                        }
                        self.ty(a);
                    }
                    self.w(">");
                }
            }
            TypeKind::Fn { params, ret } => {
                self.w("fn(");
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    self.ty(p);
                }
                self.w(") -> ");
                self.ty(ret);
            }
            TypeKind::Refined { base, refinement } => {
                self.ty(base);
                self.w(" where ");
                self.refinement(refinement);
            }
            TypeKind::Error => self.w(ERROR),
        }
    }

    fn refinement(&mut self, r: &Refinement) {
        match &r.kind {
            RefinementKind::Compare { op, value } => {
                self.w(op.as_str());
                self.w(" ");
                self.expr(value, 6);
            }
            RefinementKind::Range { lo, hi } => {
                self.expr(lo, 6);
                self.w("..");
                self.expr(hi, 6);
            }
            RefinementKind::Predicate { name, args } => {
                self.w(&name.name);
                if !args.is_empty() {
                    self.args(args);
                }
            }
            RefinementKind::Not(inner) => {
                self.w("not ");
                self.refinement_operand(inner);
            }
            RefinementKind::All(items) | RefinementKind::Any(items) => {
                let sep = if matches!(r.kind, RefinementKind::All(_)) {
                    " and "
                } else {
                    " or "
                };
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        self.w(sep);
                    }
                    self.refinement_operand(item);
                }
            }
        }
    }

    fn refinement_operand(&mut self, r: &Refinement) {
        if matches!(r.kind, RefinementKind::All(_) | RefinementKind::Any(_)) {
            self.w("(");
            self.refinement(r);
            self.w(")");
        } else {
            self.refinement(r);
        }
    }

    fn pattern(&mut self, pat: &Pattern) {
        match &pat.kind {
            PatternKind::Wildcard => self.w("_"),
            PatternKind::Error => self.w(ERROR),
            PatternKind::Binding(name) => self.w(name),
            PatternKind::Lit { negative, lit } => {
                if *negative {
                    self.w("-");
                }
                self.lit(lit);
            }
            PatternKind::Ctor { path, payload } => {
                self.w(&path_text(path));
                match payload {
                    CtorPayload::None => {}
                    CtorPayload::Positional(inner) => {
                        self.w("(");
                        self.pattern(inner);
                        self.w(")");
                    }
                    CtorPayload::Fields { fields, rest } => {
                        if fields.is_empty() && !rest {
                            self.w(" {}");
                            return;
                        }
                        self.w(" { ");
                        for (i, f) in fields.iter().enumerate() {
                            if i > 0 {
                                self.w(", ");
                            }
                            self.w(&f.name.name);
                            let shorthand = matches!(&f.pattern.kind, PatternKind::Binding(n) if *n == f.name.name);
                            if !shorthand {
                                self.w(": ");
                                self.pattern(&f.pattern);
                            }
                        }
                        if *rest {
                            self.w(if fields.is_empty() { ".." } else { ", .." });
                        }
                        self.w(" }");
                    }
                }
            }
        }
    }
}

/// Printed for error nodes. It never parses, so formatting a broken AST can
/// never silently produce a valid program. `writ fmt` refuses such files anyway.
const ERROR: &str = "<error>";

/// Maximum width of a construct printed on one line. The measure covers the
/// construct alone, never its surroundings, so the decision does not depend on
/// indentation or context and the canonical form stays unique.
const INLINE_WIDTH: usize = 60;

/// Over this width, a signature or call puts one parameter or argument per
/// line. Measured on the construct alone, like `INLINE_WIDTH`.
const LINE_WIDTH: usize = 120;

/// Width of the first line of `render`'s output, without indentation.
fn first_line_width(render: impl FnOnce(&mut Printer)) -> usize {
    let mut probe = Printer {
        flat: true,
        ..Printer::default()
    };
    render(&mut probe);
    probe.out.lines().next().map_or(0, |l| l.chars().count())
}

fn fits_inline(render: impl FnOnce(&mut Printer)) -> bool {
    let mut probe = Printer::default();
    render(&mut probe);
    !probe.out.contains('\n') && probe.out.chars().count() <= INLINE_WIDTH
}

/// Operators whose long chains wrap: 0 for `and`/`or` (one operator per
/// chain), 1 for `+` and `-`, which chain together.
fn chain_class(op: BinOp) -> Option<u8> {
    match op {
        BinOp::And | BinOp::Or => Some(0),
        BinOp::Add | BinOp::Sub => Some(1),
        _ => None,
    }
}

/// Binding strength of an expression; see GRAMMAR.md section 4.
fn precedence(e: &Expr) -> u8 {
    match &e.kind {
        ExprKind::Binary { op, .. } => op.precedence(),
        ExprKind::Unary {
            op: UnaryOp::Not, ..
        } => 3,
        ExprKind::Unary {
            op: UnaryOp::Neg, ..
        } => 8,
        ExprKind::Call { .. }
        | ExprKind::Field { .. }
        | ExprKind::Try(_)
        | ExprKind::Record { .. }
        | ExprKind::With { .. } => 9,
        _ => 10,
    }
}

/// The body's only statement, if it is an expression with no nested blocks.
fn single_simple_expr(block: &Block) -> Option<&Expr> {
    match block.stmts.as_slice() {
        [
            Stmt {
                kind: StmtKind::Expr(e),
                ..
            },
        ] if is_simple(e) => Some(e),
        _ => None,
    }
}

/// True if the expression contains no `if`, `match` or lambda.
fn is_simple(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Lambda { .. } => false,
        ExprKind::Lit(_)
        | ExprKind::Name(_)
        | ExprKind::SelfRef
        | ExprKind::Hole(_)
        | ExprKind::Error => true,
        ExprKind::List(items) => items.iter().all(is_simple),
        ExprKind::Interpolated(parts) => parts.iter().all(|p| match p {
            StrPart::Text(_) => true,
            StrPart::Expr(e) => is_simple(e),
        }),
        ExprKind::Unary { operand, .. } => is_simple(operand),
        ExprKind::Binary { lhs, rhs, .. } => is_simple(lhs) && is_simple(rhs),
        ExprKind::Call { callee, args } => {
            is_simple(callee) && args.iter().all(|a| is_simple(&a.value))
        }
        ExprKind::Field { base, .. } | ExprKind::Try(base) => is_simple(base),
        ExprKind::Record { ctor: base, fields } | ExprKind::With { base, fields } => {
            is_simple(base) && fields.iter().all(|f| is_simple(&f.value))
        }
    }
}
