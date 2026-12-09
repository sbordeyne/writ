//! Writ IR: the typed, explicit form a backend compiles. Every contract check
//! that `writ test` would run is a `Check`-like `If` + `Fail`; every value is a
//! local or a constant, so a backend never evaluates nested expressions.
//! Control flow stays structured (`If`, `Loop`), which suits both Cranelift and
//! LLVM.

use crate::span::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    Int,
    Float,
    Bool,
    Unit,
}

/// A local variable of the function, by index into `Func::locals`.
pub type Local = usize;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Operand {
    Local(Local),
    Int(i64),
    Float(f64),
    Bool(bool),
    Unit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Op {
    pub fn is_comparison(self) -> bool {
        !matches!(self, Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Rem)
    }
}

/// Where a runtime failure is reported: the module and span `writ test` would
/// name, and the `path:line:col` an executable prints.
#[derive(Clone, Debug, PartialEq)]
pub struct Site {
    pub module: usize,
    pub span: Span,
    pub location: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Rvalue {
    Use(Operand),
    /// `ty` is the operands' type. Integer arithmetic fails at `site` on
    /// overflow or division by zero.
    Binary {
        op: Op,
        ty: Ty,
        lhs: Operand,
        rhs: Operand,
        site: Site,
    },
    Not(Operand),
    Neg {
        ty: Ty,
        operand: Operand,
        site: Site,
    },
    /// A call of `Program::funcs[func]`. It fails at `site` when calls nest too deep.
    Call {
        func: usize,
        args: Vec<Operand>,
        site: Site,
    },
}

/// A piece of a failure message.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    Value(Operand, Ty),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    Set(Local, Rvalue),
    If {
        cond: Operand,
        then: Vec<Stmt>,
        els: Vec<Stmt>,
    },
    /// Runs `body` until a `Break`; `Continue` and the end of `body` run `step`
    /// before the next iteration.
    Loop {
        body: Vec<Stmt>,
        step: Vec<Stmt>,
    },
    Break,
    Continue,
    /// Sets the result, runs the function's `post` checks and returns.
    Return(Operand),
    /// Stops the program with a message.
    Fail {
        message: Vec<Part>,
        site: Site,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Func {
    /// The Writ name, for symbols and messages.
    pub name: String,
    pub params: Vec<Local>,
    pub locals: Vec<Ty>,
    pub ret: Ty,
    pub body: Vec<Stmt>,
    /// The local holding the result while `post` runs.
    pub result: Local,
    /// Checks run on every return: the result's refinement and `ensures`.
    pub post: Vec<Stmt>,
}

/// What an executable runs: `main`, or one test chosen at startup.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub funcs: Vec<Func>,
    /// Functions taking no argument, by entry number.
    pub entries: Vec<usize>,
}

/// Calls nested deeper than this fail, as in the interpreter.
pub const MAX_DEPTH: i64 = 2_000;
