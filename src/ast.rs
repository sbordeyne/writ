//! Abstract syntax tree. The AST, not the text, is the source of truth: the
//! formatter regenerates canonical text from it. Every node carries a byte span.

use crate::span::Span;
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Module {
    pub uses: Vec<Use>,
    pub decls: Vec<Decl>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Use {
    pub path: Vec<Ident>,
    pub alias: Option<Ident>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Intent {
    pub text: String,
    pub span: Span,
}

// ---------------------------------------------------------------- declarations

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Decl {
    pub public: bool,
    pub kind: DeclKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclKind {
    Fn(FnDecl),
    /// `extern fn`: a signature whose body is provided by the compiler or runtime.
    ExternFn(FnSig),
    /// `extern type`: an opaque type provided by the compiler or runtime.
    ExternType(ExternType),
    Record(RecordDecl),
    Enum(EnumDecl),
    TypeAlias(TypeAlias),
    Const(ConstDecl),
    Interface(InterfaceDecl),
    Impl(ImplDecl),
    Test(TestDecl),
}

impl DeclKind {
    /// Declared name, for items that have one.
    pub fn name(&self) -> Option<&Ident> {
        match self {
            DeclKind::Fn(f) => Some(&f.sig.name),
            DeclKind::ExternFn(sig) => Some(&sig.name),
            DeclKind::ExternType(t) => Some(&t.name),
            DeclKind::Record(r) => Some(&r.name),
            DeclKind::Enum(e) => Some(&e.name),
            DeclKind::TypeAlias(t) => Some(&t.name),
            DeclKind::Const(c) => Some(&c.name),
            DeclKind::Interface(i) => Some(&i.name),
            DeclKind::Impl(_) | DeclKind::Test(_) => None,
        }
    }

    pub fn intent(&self) -> Option<&Intent> {
        match self {
            DeclKind::Fn(f) => f.sig.intent.as_ref(),
            DeclKind::ExternFn(sig) => sig.intent.as_ref(),
            DeclKind::ExternType(t) => t.intent.as_ref(),
            DeclKind::Record(r) => r.intent.as_ref(),
            DeclKind::Enum(e) => e.intent.as_ref(),
            DeclKind::TypeAlias(t) => t.intent.as_ref(),
            DeclKind::Const(c) => c.intent.as_ref(),
            DeclKind::Interface(i) => i.intent.as_ref(),
            DeclKind::Impl(_) | DeclKind::Test(_) => None,
        }
    }

    pub fn keyword(&self) -> &'static str {
        match self {
            DeclKind::Fn(_) => "fn",
            DeclKind::ExternFn(_) => "extern fn",
            DeclKind::ExternType(_) => "extern type",
            DeclKind::Record(_) => "record",
            DeclKind::Enum(_) => "enum",
            DeclKind::TypeAlias(_) => "type",
            DeclKind::Const(_) => "const",
            DeclKind::Interface(_) => "interface",
            DeclKind::Impl(_) => "impl",
            DeclKind::Test(_) => "test",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FnSig {
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub requires: Vec<Expr>,
    pub ensures: Vec<Expr>,
    /// A termination measure: an `Int` at least 0 that each recursive call lowers.
    pub decreases: Option<Expr>,
    pub intent: Option<Intent>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FnDecl {
    pub sig: FnSig,
    pub body: Block,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct GenericParam {
    pub name: Ident,
    pub bounds: Vec<Type>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Param {
    SelfParam(Span),
    /// `var self`: the method changes its receiver (D054).
    VarSelf(Span),
    /// `mutable` for `var name: Type`: the function changes the caller's binding (D054).
    Named {
        name: Ident,
        ty: Type,
        mutable: bool,
    },
}

impl Param {
    pub fn is_self(&self) -> bool {
        matches!(self, Param::SelfParam(_) | Param::VarSelf(_))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ExternType {
    /// `Db` in `extern type Db.Write`: the type this one is nested in.
    pub owner: Option<Ident>,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub intent: Option<Intent>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RecordDecl {
    /// `Net` in `record Net.Response`: the type this one is nested in.
    pub owner: Option<Ident>,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub intent: Option<Intent>,
    pub fields: Vec<FieldDecl>,
    pub invariants: Vec<Expr>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldDecl {
    pub name: Ident,
    pub ty: Type,
    /// `@data(name: "userId")` lines before a record field (D125).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<Attribute>,
}

/// `@name(label: literal, ...)`: how a value is encoded, never what it means.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Attribute {
    pub name: Ident,
    pub args: Vec<AttributeArg>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AttributeArg {
    pub label: Ident,
    pub value: Lit,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EnumDecl {
    /// `Fs` in `enum Fs.Error`: the type this one is nested in.
    pub owner: Option<Ident>,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub intent: Option<Intent>,
    pub variants: Vec<Variant>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Variant {
    pub name: Ident,
    pub payload: VariantPayload,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VariantPayload {
    Unit,
    Positional(Type),
    Fields(Vec<FieldDecl>),
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TypeAlias {
    /// `Db` in `type Db.Error = ...`: the type this one is nested in.
    pub owner: Option<Ident>,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub ty: Type,
    pub intent: Option<Intent>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ConstDecl {
    pub name: Ident,
    pub ty: Type,
    pub value: Expr,
    pub intent: Option<Intent>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct InterfaceDecl {
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub intent: Option<Intent>,
    pub methods: Vec<FnSig>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ImplDecl {
    /// `<T>` in `impl<T> List<T>`.
    pub generics: Vec<GenericParam>,
    pub interface: Option<Type>,
    pub target: Type,
    pub methods: Vec<Method>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Method {
    pub public: bool,
    /// `extern fn` method: provided by the compiler or runtime; `decl.body` is empty.
    #[serde(rename = "extern")]
    pub external: bool,
    pub decl: FnDecl,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TestDecl {
    pub name: String,
    /// Capabilities the test needs; the runner supplies fakes (D055).
    pub params: Vec<Param>,
    pub body: Block,
    pub span: Span,
}

// ---------------------------------------------------------------- types

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Type {
    pub kind: TypeKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TypeKind {
    Named {
        path: Vec<Ident>,
        args: Vec<Type>,
    },
    Fn {
        params: Vec<Type>,
        ret: Box<Type>,
    },
    Refined {
        base: Box<Type>,
        refinement: Box<Refinement>,
    },
    /// A type that failed to parse (already reported). Later passes skip it silently.
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Refinement {
    pub kind: RefinementKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefinementKind {
    /// `> 0`: the implicit subject compared with a value.
    Compare {
        op: BinOp,
        value: Expr,
    },
    /// `0..100`: half-open range.
    Range {
        lo: Expr,
        hi: Expr,
    },
    /// `nonempty`, `len_between(min: 1, max: 64)`.
    Predicate {
        name: Ident,
        args: Vec<Arg>,
    },
    Not(Box<Refinement>),
    /// `a and b and c`
    All(Vec<Refinement>),
    /// `a or b or c`
    Any(Vec<Refinement>),
}

// ---------------------------------------------------------------- statements

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StmtKind {
    Let {
        mutable: bool,
        name: Ident,
        ty: Option<Type>,
        value: Expr,
    },
    Assign {
        target: Expr,
        value: Expr,
    },
    Return(Option<Expr>),
    Break,
    Continue,
    While {
        cond: Expr,
        /// `invariant` clauses: hold on entry and after every iteration.
        invariants: Vec<Expr>,
        /// A termination measure: an `Int` at least 0 that every iteration lowers.
        decreases: Option<Expr>,
        body: Block,
    },
    For {
        /// `None` when the loop header failed to parse (already reported).
        var: Option<Ident>,
        iter: Expr,
        /// `invariant` clauses: hold on entry and after every iteration.
        invariants: Vec<Expr>,
        body: Block,
    },
    Assert(Expr),
    Note(String),
    Expr(Expr),
}

// ---------------------------------------------------------------- expressions

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExprKind {
    Lit(Lit),
    Name(String),
    SelfRef,
    /// Typed hole: `?` or `?name`.
    Hole(Option<String>),
    List(Vec<Expr>),
    Unary {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Arg>,
    },
    Field {
        base: Box<Expr>,
        name: Ident,
    },
    /// Postfix `?`: propagate an `Err` / `None`.
    Try(Box<Expr>),
    Record {
        ctor: Box<Expr>,
        fields: Vec<FieldInit>,
    },
    With {
        base: Box<Expr>,
        fields: Vec<FieldInit>,
    },
    If {
        branches: Vec<IfBranch>,
        else_block: Option<Block>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Lambda {
        params: Vec<LambdaParam>,
        ret: Option<Type>,
        body: Block,
    },
    /// `f"total: {amount}"`.
    Interpolated(Vec<StrPart>),
    /// An expression that failed to parse (already reported). Later passes skip it silently.
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StrPart {
    Text(String),
    Expr(Expr),
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lit {
    Int(String),
    Float(String),
    Str(String),
    Bool(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnaryOp {
    Neg,
    Not,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BinOp {
    Implies,
    And,
    Or,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Range,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl BinOp {
    pub fn as_str(self) -> &'static str {
        match self {
            BinOp::Implies => "=>",
            BinOp::And => "and",
            BinOp::Or => "or",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::Range => "..",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
        }
    }

    /// Binding strength; see GRAMMAR.md section 4.
    pub fn precedence(self) -> u8 {
        match self {
            BinOp::Implies => 1,
            BinOp::And | BinOp::Or => 2,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => 4,
            BinOp::Range => 5,
            BinOp::Add | BinOp::Sub => 6,
            BinOp::Mul | BinOp::Div | BinOp::Rem => 7,
        }
    }

    pub fn is_comparison(self) -> bool {
        self.precedence() == 4
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Arg {
    pub label: Option<Ident>,
    pub value: Expr,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldInit {
    pub name: Ident,
    pub value: Expr,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct IfBranch {
    pub cond: Expr,
    pub body: Block,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Block,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LambdaParam {
    pub name: Ident,
    pub ty: Option<Type>,
}

// ---------------------------------------------------------------- patterns

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternKind {
    Wildcard,
    Binding(String),
    Lit {
        negative: bool,
        lit: Lit,
    },
    Ctor {
        path: Vec<Ident>,
        payload: CtorPayload,
    },
    /// A pattern that failed to parse (already reported). Later passes skip it silently.
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CtorPayload {
    None,
    Positional(Box<Pattern>),
    Fields {
        fields: Vec<FieldPattern>,
        rest: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldPattern {
    pub name: Ident,
    pub pattern: Pattern,
}

impl Block {
    /// Calls `f` on every expression of the block, outermost first.
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Expr)) {
        for s in &self.stmts {
            match &s.kind {
                StmtKind::Let { value, .. } | StmtKind::Assert(value) | StmtKind::Expr(value) => {
                    value.walk(f)
                }
                StmtKind::Assign { target, value } => {
                    target.walk(f);
                    value.walk(f);
                }
                StmtKind::Return(value) => value.iter().for_each(|v| v.walk(f)),
                StmtKind::While {
                    cond,
                    invariants,
                    decreases,
                    body,
                } => {
                    cond.walk(f);
                    invariants.iter().for_each(|i| i.walk(f));
                    decreases.iter().for_each(|d| d.walk(f));
                    body.walk(f);
                }
                StmtKind::For {
                    iter,
                    invariants,
                    body,
                    ..
                } => {
                    iter.walk(f);
                    invariants.iter().for_each(|i| i.walk(f));
                    body.walk(f);
                }
                StmtKind::Break | StmtKind::Continue | StmtKind::Note(_) => {}
            }
        }
    }
}

impl Expr {
    /// Calls `f` on this expression and every expression inside it, outermost first.
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Expr)) {
        f(self);
        match &self.kind {
            ExprKind::List(items) => items.iter().for_each(|i| i.walk(f)),
            ExprKind::Unary { operand, .. } | ExprKind::Try(operand) => operand.walk(f),
            ExprKind::Binary { lhs, rhs, .. } => {
                lhs.walk(f);
                rhs.walk(f);
            }
            ExprKind::Call { callee, args } => {
                callee.walk(f);
                args.iter().for_each(|a| a.value.walk(f));
            }
            ExprKind::Field { base, .. } => base.walk(f),
            ExprKind::Record { ctor, fields } => {
                ctor.walk(f);
                fields.iter().for_each(|fi| fi.value.walk(f));
            }
            ExprKind::With { base, fields } => {
                base.walk(f);
                fields.iter().for_each(|fi| fi.value.walk(f));
            }
            ExprKind::If {
                branches,
                else_block,
            } => {
                for b in branches {
                    b.cond.walk(f);
                    b.body.walk(f);
                }
                else_block.iter().for_each(|b| b.walk(f));
            }
            ExprKind::Match { scrutinee, arms } => {
                scrutinee.walk(f);
                for arm in arms {
                    arm.guard.iter().for_each(|g| g.walk(f));
                    arm.body.walk(f);
                }
            }
            ExprKind::Lambda { body, .. } => body.walk(f),
            ExprKind::Interpolated(parts) => {
                for part in parts {
                    if let StrPart::Expr(e) = part {
                        e.walk(f);
                    }
                }
            }
            ExprKind::Lit(_)
            | ExprKind::Name(_)
            | ExprKind::SelfRef
            | ExprKind::Hole(_)
            | ExprKind::Error => {}
        }
    }
}
