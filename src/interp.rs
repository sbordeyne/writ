//! Tree-walking interpreter (M4): enough to run `test` blocks. It checks
//! contracts at runtime: `requires` before a call, `ensures` after it (with
//! `result` and `old(e)`), refinements on parameters, return values, record
//! fields and annotated `let`s, record invariants whenever a record is built
//! or changed, and `assert`. Values are immutable; `var self` and `var`
//! parameters write their final value back into the caller's binding.

use crate::ast::*;
use crate::bigint::BigInt;
use crate::resolve::DefId;
use crate::span::Span;
use crate::types::env::{Env, Item};
use crate::types::ty::{self, Ty};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const NET: &str = "std.net::Net";
const LISTEN: &str = "std.net::Net::Listen";
const PROCESS: &str = "std.process::Process";
const CLOCK: &str = "std.time::Clock";
const RANDOM: &str = "std.random::Random";
const BITS: &str = "std.bits::Bits";
const FS: &str = "std.fs::Fs";
const FS_READ: &str = "std.fs::Fs::Read";
const FS_ERROR: &str = "std.fs::Fs::Error";
const NET_ERROR: &str = "std.net::Net::Error";
const DB_READ: &str = "std.db::Db::Read";
const DB_WRITE: &str = "std.db::Db::Write";
const SQL: &str = "std.sql::Sql";
const SQL_DB: &str = "std.sql::Sql::Db";
const SQL_READ: &str = "std.sql::Sql::Read";
/// `Time.DateTime`, which documents hold as `Data.Time`.
const DATETIME: &str = "std.time::Time::DateTime";
const CONSOLE: &str = "std.console::Console";
const LOG: &str = "std.log::Log";
const ENV: &str = "std.env::Env";
/// The fake clock's first reading: 2024-01-01T00:00:00Z, in milliseconds.
const CLOCK_START: i128 = 1_704_067_200_000;
const RANDOM_SEED: u64 = 0x5eed_c10c;

const RANGE_TOO_LARGE: &str = "range too large to iterate: a bound is beyond 128 bits";

/// Failures that come from the interpreter's limits rather than from a contract.
fn is_resource_limit(message: &str) -> bool {
    message.starts_with("step limit exceeded")
        || message == "recursion too deep"
        || message == RANGE_TOO_LARGE
}

/// Evaluation steps allowed per test before it is stopped as a likely infinite loop.
const FUEL: u64 = 10_000_000;
/// Nested calls allowed before a test is stopped as runaway recursion.
const MAX_DEPTH: usize = 2_000;

pub struct TestOutcome {
    pub module: usize,
    pub name: String,
    pub result: Outcome,
    /// Inputs tried, for a property; 0 for a test.
    pub cases: usize,
}

/// Options for property-based testing (`writ test --properties`).
#[derive(Clone, Copy, Debug)]
pub struct PropertyOptions {
    /// Valid inputs to try per function.
    pub cases: usize,
    pub seed: u64,
}

pub enum Outcome {
    Passed,
    /// Why it failed, in which module and where.
    Failed {
        message: String,
        module: usize,
        span: Span,
    },
    Skipped(String),
}

#[derive(Clone, Debug)]
enum Value<'a> {
    Int(i128),
    /// An `Int` beyond 128 bits (D057). Always normalised: a value that fits is an `Int`.
    Big(Rc<BigInt>),
    Float(f64),
    Bool(bool),
    Str(Rc<str>),
    Bytes(Rc<[u8]>),
    List(Rc<Vec<Value<'a>>>),
    Map(Rc<Vec<(Value<'a>, Value<'a>)>>),
    /// Distinct items in insertion order.
    Set(Rc<Vec<Value<'a>>>),
    Range(i128, i128),
    /// A record (`ctor` = `owner` = the record) or a variant (`ctor` is the
    /// variant, `owner` its enum). A positional payload is the field `"0"`.
    Data {
        ctor: Rc<str>,
        owner: Rc<str>,
        fields: Rc<Vec<(String, Value<'a>)>>,
    },
    Closure(Rc<Closure<'a>>),
    FnItem(DefId),
    Ctor(DefId),
    /// A capability fake: the DefId of its type (`std.time::Clock`), and the
    /// directory it is limited to (`Fs.within`), empty for the whole fake.
    Cap(Rc<str>, Rc<str>),
}

#[derive(Debug)]
struct Closure<'a> {
    module: usize,
    params: Vec<String>,
    body: &'a Block,
    captured: HashMap<String, Value<'a>>,
}

impl PartialEq for Value<'_> {
    fn eq(&self, other: &Self) -> bool {
        use Value::*;
        match (self, other) {
            (Int(a), Int(b)) => a == b,
            (Big(a), Big(b)) => a == b,
            (Float(a), Float(b)) => a == b,
            (Bool(a), Bool(b)) => a == b,
            (Str(a), Str(b)) => a == b,
            (Bytes(a), Bytes(b)) => a == b,
            (List(a), List(b)) => a == b,
            (Map(a), Map(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(k, v)| b.iter().any(|(k2, v2)| k == k2 && v == v2))
            }
            (Set(a), Set(b)) => a.len() == b.len() && a.iter().all(|x| b.contains(x)),
            (Range(a, b), Range(c, d)) => a == c && b == d,
            (
                Data {
                    ctor: a, fields: f, ..
                },
                Data {
                    ctor: b, fields: g, ..
                },
            ) => a == b && f == g,
            (FnItem(a), FnItem(b)) | (Ctor(a), Ctor(b)) => a == b,
            (Closure(a), Closure(b)) => Rc::ptr_eq(a, b),
            (Cap(a, x), Cap(b, y)) => a == b && x == y,
            _ => false,
        }
    }
}

fn short(id: &str) -> &str {
    id.rsplit("::").next().unwrap_or(id)
}

impl std::fmt::Display for Value<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Int(n) => write!(f, "{n}"),
            Value::Big(n) => write!(f, "{n}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Str(s) => write!(f, "{s}"),
            Value::Bytes(b) => {
                let hex: Vec<String> = b.iter().map(|x| format!("{x:02x}")).collect();
                write!(f, "Bytes({})", hex.join(" "))
            }
            Value::List(items) => {
                let parts: Vec<String> = items.iter().map(|v| v.to_string()).collect();
                write!(f, "[{}]", parts.join(", "))
            }
            Value::Map(entries) => write!(f, "Map({} entries)", entries.len()),
            Value::Set(items) => write!(f, "Set({} items)", items.len()),
            Value::Range(a, b) => write!(f, "{a}..{b}"),
            Value::Data { ctor, fields, .. } => {
                let name = short(ctor);
                match fields.as_slice() {
                    [] => write!(f, "{name}"),
                    [(n, v)] if n == "0" => write!(f, "{name}({v})"),
                    _ => {
                        let parts: Vec<String> =
                            fields.iter().map(|(n, v)| format!("{n}: {v}")).collect();
                        write!(f, "{name} {{ {} }}", parts.join(", "))
                    }
                }
            }
            Value::Closure(_) | Value::FnItem(_) | Value::Ctor(_) => write!(f, "<function>"),
            Value::Cap(id, _) => write!(f, "<{}>", short(id)),
        }
    }
}

struct Failure {
    message: String,
    module: usize,
    span: Span,
}

enum Flow<'a> {
    Return(Value<'a>),
    Break,
    Continue,
    Fail(Failure),
}

type R<'a, T> = Result<T, Flow<'a>>;

#[derive(Default)]
struct Frame<'a> {
    module: usize,
    locals: HashMap<String, Value<'a>>,
    result: Option<Value<'a>>,
    olds: HashMap<Span, Value<'a>>,
    /// The record whose invariant is being checked.
    self_value: Option<Value<'a>>,
}

/// A callable function or method body found in the program.
#[derive(Clone)]
struct Callable<'a> {
    module: usize,
    sig: &'a FnSig,
    /// `None` for an `extern fn`, run by a builtin.
    body: Option<&'a Block>,
    /// Key of the builtin for an `extern fn`: owner type id (or "") and name.
    owner: String,
}

pub(crate) struct Interp<'e, 'a> {
    env: &'e Env<'a>,
    fuel: u64,
    depth: usize,
    /// For each call being run: its signature and its `decreases` measure.
    measures: Vec<(*const FnSig, Option<Value<'a>>)>,
    /// For each call being run: its generic parameters' types, bound from the
    /// call's type (what `Data.decode` decodes into).
    substs: Vec<HashMap<String, Ty>>,
    /// Set by `decode_text`: text also decodes into `Int`, `Float`, `Bool`.
    text_scalars: bool,
    methods: HashMap<(String, String), Callable<'a>>,
    consts: HashMap<DefId, Value<'a>>,
    /// Obligations proved statically (module, span of the clause, result type
    /// or call site): their runtime checks are skipped.
    proven: &'e HashSet<(usize, Span)>,
    /// How many runtime checks were skipped because they were proved, by
    /// obligation (module, span).
    pub(crate) skipped: HashMap<(usize, Span), usize>,
    /// State of the capability fakes, reset for every test.
    clock: i128,
    random: Rng,
    /// The fake file system: the text of each file, by path from its root.
    files: std::collections::BTreeMap<String, String>,
    /// The fake database: the entries of each table, in insertion order.
    tables: Tables,
    /// The fake network: the response stubbed for each URL.
    stubs: Vec<(String, Value<'a>)>,
    /// The listening side: real sockets under `writ run`, injected requests in tests.
    listen: Listening,
    /// DNS lookups and TCP client streams (`std.net`, D281).
    sockets: crate::sockets::Sockets,
    /// The fake programs: the output stubbed for each name.
    programs: Vec<(String, Value<'a>)>,
    /// Open SQLite databases by path: files under `writ run`, in memory in tests.
    databases: HashMap<String, rusqlite::Connection>,
    /// Whether capabilities are fakes (`writ test`) or act on the machine (`writ run`).
    host: Host,
    console: FakeConsole,
    /// The fake log's records, as JSON lines.
    log: Vec<String>,
    /// The fake environment's variables and arguments; `writ run` reads the real ones.
    vars: std::collections::BTreeMap<String, String>,
    args: Vec<String>,
}

/// Where capabilities act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Host {
    /// Deterministic fakes, reset for every test (D055).
    Fake,
    /// The real terminal, environment, clock, randomness and files (`writ run`).
    Real,
}

/// What a test's `Console` printed, and the input it was fed.
#[derive(Default)]
struct FakeConsole {
    out: String,
    err: String,
    input: std::collections::VecDeque<String>,
}

impl<'e, 'a> Interp<'e, 'a> {
    pub(crate) fn new(env: &'e Env<'a>, proven: &'e HashSet<(usize, Span)>) -> Self {
        let mut interp = Interp {
            env,
            fuel: FUEL,
            depth: 0,
            measures: Vec::new(),
            substs: Vec::new(),
            text_scalars: false,
            methods: HashMap::new(),
            consts: HashMap::new(),
            proven,
            skipped: HashMap::new(),
            clock: CLOCK_START,
            random: Rng(RANDOM_SEED),
            files: Default::default(),
            tables: Tables::default(),
            stubs: Vec::new(),
            listen: Listening::default(),
            sockets: Default::default(),
            programs: Vec::new(),
            databases: HashMap::new(),
            host: Host::Fake,
            console: FakeConsole::default(),
            log: Vec::new(),
            vars: Default::default(),
            args: Vec::new(),
        };
        interp.index_methods();
        interp
    }

    /// An interpreter whose capabilities act on the machine, for `writ run`:
    /// no step limit, a randomly seeded `Random`, and `args` as the arguments.
    pub(crate) fn real(
        env: &'e Env<'a>,
        proven: &'e HashSet<(usize, Span)>,
        args: Vec<String>,
    ) -> Self {
        let mut interp = Interp::new(env, proven);
        interp.host = Host::Real;
        interp.fuel = u64::MAX;
        interp.random = Rng(entropy());
        interp.args = args;
        interp
    }

    /// Fresh capability fakes, as every test and property case starts with.
    fn reset_fakes(&mut self) {
        self.clock = CLOCK_START;
        self.random = Rng(RANDOM_SEED);
        self.files.clear();
        self.tables = Tables::default();
        self.stubs.clear();
        self.listen = Listening::default();
        self.sockets = Default::default();
        self.programs.clear();
        self.databases.clear();
        self.console = FakeConsole::default();
        self.log.clear();
        self.vars.clear();
        self.args.clear();
    }

    /// True (and counted) if the obligation at `span` was proved.
    fn proved(&mut self, module: usize, span: Span) -> bool {
        let proved = self.proven.contains(&(module, span));
        if proved {
            *self.skipped.entry((module, span)).or_default() += 1;
        }
        proved
    }
}

/// Runs every test of the `modules` given; each test gets fresh fakes for the
/// capabilities it declares.
pub(crate) fn run_tests(interp: &mut Interp, modules: &[usize]) -> Vec<TestOutcome> {
    let env = interp.env;
    let mut out = Vec::new();
    for &m in modules {
        for decl in &env.modules[m].ast.decls {
            if let DeclKind::Test(t) = &decl.kind {
                interp.fuel = FUEL;
                interp.reset_fakes();
                interp.depth = 0;
                let result = interp.run_test(m, t);
                out.push(TestOutcome {
                    module: m,
                    name: t.name.clone(),
                    result,
                    cases: 0,
                });
            }
        }
    }
    out
}

fn fail<'a, T>(message: impl Into<String>, module: usize, span: Span) -> R<'a, T> {
    Err(Flow::Fail(Failure {
        message: message.into(),
        module,
        span,
    }))
}

fn data<'a>(ctor: &str, owner: &str, fields: Vec<(String, Value<'a>)>) -> Value<'a> {
    Value::Data {
        ctor: Rc::from(ctor),
        owner: Rc::from(owner),
        fields: Rc::new(fields),
    }
}

fn unit<'a>() -> Value<'a> {
    data("std.prelude::Unit::Unit", ty::UNIT, Vec::new())
}

fn wrap<'a>(owner: &str, variant: &str, payload: Option<Value<'a>>) -> Value<'a> {
    let fields = payload
        .map(|v| vec![("0".to_string(), v)])
        .unwrap_or_default();
    data(&format!("{owner}::{variant}"), owner, fields)
}

fn payload<'a>(v: &Value<'a>) -> Option<Value<'a>> {
    match v {
        Value::Data { fields, .. } => fields
            .iter()
            .find(|(n, _)| n == "0")
            .map(|(_, v)| v.clone()),
        _ => None,
    }
}

fn ctor_name<'v>(v: &'v Value<'_>) -> Option<&'v str> {
    match v {
        Value::Data { ctor, .. } => Some(short(ctor)),
        _ => None,
    }
}

impl<'e, 'a> Interp<'e, 'a> {
    fn index_methods(&mut self) {
        for imp in &self.env.impls {
            let Some(target) = &imp.target else {
                continue;
            };
            for m in &imp.decl.methods {
                let key = (target.0.clone(), m.decl.sig.name.name.clone());
                let callable = Callable {
                    module: imp.module,
                    sig: &m.decl.sig,
                    body: (!m.external).then_some(&m.decl.body),
                    owner: target.0.clone(),
                };
                self.methods.entry(key).or_insert(callable);
            }
        }
    }

    fn src(&self, m: usize, span: Span) -> &'a str {
        self.env.modules[m].src.get(span.lo..span.hi).unwrap_or("?")
    }

    fn def_at(&self, m: usize, span: Span) -> Option<DefId> {
        self.env.def_at(m, span).cloned()
    }

    fn run_test(&mut self, m: usize, t: &'a TestDecl) -> Outcome {
        let mut frame = Frame {
            module: m,
            ..Frame::default()
        };
        for p in &t.params {
            let Param::Named { name, ty, .. } = p else {
                continue;
            };
            let cap = match self.env.lower(m, ty) {
                Ty::Named(def, _) => def.0,
                other => other.to_string(),
            };
            frame.locals.insert(
                format!("local:{}", name.span.lo),
                Value::Cap(Rc::from(cap.as_str()), Rc::from("")),
            );
        }
        match self.block(&mut frame, &t.body) {
            Ok(_) | Err(Flow::Return(_)) => Outcome::Passed,
            Err(Flow::Fail(f)) => Outcome::Failed {
                message: f.message,
                module: f.module,
                span: f.span,
            },
            Err(Flow::Break | Flow::Continue) => Outcome::Passed,
        }
    }

    fn tick(&mut self, m: usize, span: Span) -> R<'a, ()> {
        if self.fuel == 0 {
            return fail("step limit exceeded: the test may loop forever", m, span);
        }
        self.fuel -= 1;
        Ok(())
    }

    // ------------------------------------------------------------ statements

    fn block(&mut self, f: &mut Frame<'a>, b: &'a Block) -> R<'a, Value<'a>> {
        let mut last = unit();
        for (i, s) in b.stmts.iter().enumerate() {
            let is_last = i + 1 == b.stmts.len();
            match &s.kind {
                StmtKind::Expr(e) if is_last => last = self.expr(f, e)?,
                _ => self.stmt(f, s)?,
            }
        }
        Ok(last)
    }

    fn stmt(&mut self, f: &mut Frame<'a>, s: &'a Stmt) -> R<'a, ()> {
        let m = f.module;
        match &s.kind {
            StmtKind::Let {
                name, ty, value, ..
            } => {
                let v = self.expr(f, value)?;
                if let Some(ty) = ty {
                    self.refinement_of(f, ty, &v, &name.name)?;
                }
                f.locals.insert(format!("local:{}", name.span.lo), v);
            }
            StmtKind::Assign { target, value } => {
                let v = match self.update_of(f, target, value)? {
                    Some(v) => v,
                    None => self.expr(f, value)?,
                };
                self.assign(f, target, v)?;
            }
            StmtKind::Return(v) => {
                let v = match v {
                    Some(e) => self.expr(f, e)?,
                    None => unit(),
                };
                return Err(Flow::Return(v));
            }
            StmtKind::Break => return Err(Flow::Break),
            StmtKind::Continue => return Err(Flow::Continue),
            StmtKind::While {
                cond,
                invariants,
                decreases,
                body,
            } => {
                self.loop_invariants(f, invariants, "on entry")?;
                let mut previous = None;
                loop {
                    self.tick(m, s.span)?;
                    if !self.truth(f, cond)? {
                        break;
                    }
                    if let Some(d) = decreases {
                        self.loop_measure(f, d, &mut previous)?;
                    }
                    match self.block(f, body) {
                        Ok(_) | Err(Flow::Continue) => {}
                        Err(Flow::Break) => break,
                        Err(other) => return Err(other),
                    }
                    self.loop_invariants(f, invariants, "after an iteration")?;
                }
            }
            StmtKind::For {
                var,
                iter,
                invariants,
                body,
            } => {
                let (items, start): (Vec<Value>, Option<i128>) = match self.expr(f, iter)? {
                    Value::List(items) => (items.iter().cloned().collect(), None),
                    Value::Range(lo, hi) => ((lo..hi.max(lo)).map(Value::Int).collect(), Some(lo)),
                    other => return fail(format!("cannot iterate over {other}"), m, iter.span),
                };
                let range = start.is_some();
                let id = var.as_ref().map(|v| format!("local:{}", v.span.lo));
                // In an invariant, a range loop's variable is the next position (D086).
                let next = |f: &mut Frame<'a>, at: Value<'a>| {
                    if let (Some(id), true) = (&id, range) {
                        f.locals.insert(id.clone(), at);
                    }
                };
                if let Some(lo) = start {
                    next(f, Value::Int(lo));
                }
                self.loop_invariants(f, invariants, "on entry")?;
                for item in items {
                    self.tick(m, s.span)?;
                    let following = match &item {
                        Value::Int(i) => Value::Int(i + 1),
                        other => other.clone(),
                    };
                    if let Some(id) = &id {
                        f.locals.insert(id.clone(), item);
                    }
                    match self.block(f, body) {
                        Ok(_) | Err(Flow::Continue) => {}
                        Err(Flow::Break) => break,
                        Err(other) => return Err(other),
                    }
                    next(f, following);
                    self.loop_invariants(f, invariants, "after an iteration")?;
                }
            }
            StmtKind::Assert(e) => {
                // A failed comparison shows both sides, the usual question when a test fails.
                if let ExprKind::Binary { op, lhs, rhs } = &e.kind
                    && matches!(
                        op,
                        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                    )
                {
                    let (a, b) = (self.expr(f, lhs)?, self.expr(f, rhs)?);
                    let text = |side: &Expr| {
                        self.env.modules[m].types.get(&side.span).is_some_and(
                            |t| matches!(t, Ty::Named(d, _) if d.0 == crate::types::ty::STRING),
                        )
                    };
                    let show = |v: &Value, quoted: bool| match v {
                        Value::Str(s) if quoted => format!("\"{s}\""),
                        _ => v.to_string(),
                    };
                    let shown = (show(&a, text(lhs)), show(&b, text(rhs)));
                    if self.apply_binary(*op, a, b, m, e.span)? != Value::Bool(true) {
                        return fail(
                            format!(
                                "assertion failed: {} (left: {}, right: {})",
                                self.src(m, e.span),
                                shown.0,
                                shown.1
                            ),
                            m,
                            e.span,
                        );
                    }
                } else if !self.truth(f, e)? {
                    return fail(
                        format!("assertion failed: {}", self.src(m, e.span)),
                        m,
                        e.span,
                    );
                }
            }
            StmtKind::Note(_) => {}
            StmtKind::Expr(e) => {
                self.expr(f, e)?;
            }
        }
        Ok(())
    }

    /// What the callee's generic parameters stand for, from the call's type
    /// as the type checker recorded it (with the caller's own parameters
    /// replaced): `T` in `Data.decode<T>` from `let c: Config = d.decode()?`.
    fn call_subst(&self, c: &Callable<'a>, caller: usize, call_span: Span) -> HashMap<String, Ty> {
        let mut out = HashMap::new();
        let (Some(ret), Some(found)) = (
            &c.sig.ret,
            self.env
                .modules
                .get(caller)
                .and_then(|m| m.types.get(&call_span)),
        ) else {
            return out;
        };
        let found = match self.substs.last() {
            Some(s) if !s.is_empty() => found.subst(s),
            _ => found.clone(),
        };
        crate::verify::bind_params(&self.env.lower(c.module, ret), &found, &mut out);
        out
    }

    // ------------------------------------------------------------ documents

    /// A value as a `Data` document (`to_data`), as `ToData` describes it.
    fn encode_value(&self, v: &Value<'a>) -> Value<'a> {
        let d = |variant: &str, payload: Option<Value<'a>>| wrap(ty::DATA, variant, payload);
        match v {
            Value::Data { owner, .. } if &**owner == DATETIME => d("Time", Some(v.clone())),
            Value::Int(_) | Value::Big(_) => d("Int", Some(v.clone())),
            Value::Float(_) => d("Float", Some(v.clone())),
            Value::Bool(_) => d("Bool", Some(v.clone())),
            Value::Str(_) => d("Text", Some(v.clone())),
            Value::Bytes(_) => d("Bytes", Some(v.clone())),
            Value::List(items) => d(
                "List",
                Some(Value::List(Rc::new(
                    items.iter().map(|x| self.encode_value(x)).collect(),
                ))),
            ),
            Value::Set(items) => d(
                "List",
                Some(Value::List(Rc::new(
                    items.iter().map(|x| self.encode_value(x)).collect(),
                ))),
            ),
            Value::Map(entries) => {
                if entries.iter().all(|(k, _)| matches!(k, Value::Str(_))) {
                    let table = entries
                        .iter()
                        .map(|(k, x)| entry(&k.to_string(), self.encode_value(x)))
                        .collect();
                    d("Table", Some(Value::List(Rc::new(table))))
                } else {
                    let pairs = entries
                        .iter()
                        .map(|(k, x)| {
                            let pair = vec![self.encode_value(k), self.encode_value(x)];
                            d("List", Some(Value::List(Rc::new(pair))))
                        })
                        .collect();
                    d("List", Some(Value::List(Rc::new(pairs))))
                }
            }
            Value::Data { owner, .. } if &**owner == ty::DATA => v.clone(),
            Value::Data { owner, .. } if &**owner == ty::UNIT => d("Null", None),
            Value::Data {
                owner,
                ctor,
                fields,
            } if &**owner == ty::OPTION => match fields.first() {
                Some((_, x)) if ctor.ends_with("::Some") => self.encode_value(x),
                _ => d("Null", None),
            },
            Value::Data { ctor, fields, .. } => {
                let mut table = Vec::new();
                let names = self.document_names(ctor);
                for (i, (name, x)) in fields.iter().enumerate() {
                    if matches!(x, Value::Data { owner, ctor, .. } if &**owner == ty::OPTION && ctor.ends_with("::None"))
                    {
                        continue;
                    }
                    let key = names.get(i).cloned().unwrap_or_else(|| name.clone());
                    table.push(entry(&key, self.encode_value(x)));
                }
                match self.env.items.get(&DefId(ctor.to_string())) {
                    Some(Item::Variant { decl, index, .. }) => {
                        let variant = decl.variants[*index].name.name.clone();
                        match &decl.variants[*index].payload {
                            VariantPayload::Unit => d("Text", Some(text(&variant))),
                            VariantPayload::Positional(_) => {
                                let payload = fields
                                    .first()
                                    .map_or(d("Null", None), |(_, x)| self.encode_value(x));
                                d(
                                    "Table",
                                    Some(Value::List(Rc::new(vec![entry(&variant, payload)]))),
                                )
                            }
                            VariantPayload::Fields(_) => {
                                let inner = d("Table", Some(Value::List(Rc::new(table))));
                                d(
                                    "Table",
                                    Some(Value::List(Rc::new(vec![entry(&variant, inner)]))),
                                )
                            }
                        }
                    }
                    _ => d("Table", Some(Value::List(Rc::new(table)))),
                }
            }
            _ => d("Null", None),
        }
    }

    /// The document name of each field of a record or variant: its `@data`
    /// name, or its own.
    fn document_names(&self, ctor: &str) -> Vec<String> {
        let fields: &[FieldDecl] = match self.env.items.get(&DefId(ctor.to_string())) {
            Some(Item::Record { decl, .. }) => &decl.fields,
            Some(Item::Variant { decl, index, .. }) => match &decl.variants[*index].payload {
                VariantPayload::Fields(fs) => fs,
                _ => &[],
            },
            _ => &[],
        };
        fields.iter().map(document_name).collect()
    }

    /// A value from text, which formats without its type write as text: the
    /// `Ok` of the std function `parser` (`Base64.decode` for `Bytes`,
    /// `Time.parse_rfc3339` for dates and times), as compiled code does.
    fn parsed_by(
        &mut self,
        parser: (&str, &str),
        text: Option<Value<'a>>,
        path: &str,
        d: &Value<'a>,
        expected: &str,
    ) -> Result<Value<'a>, Value<'a>> {
        let key = (parser.0.to_string(), parser.1.to_string());
        let (Some(c), Some(text)) = (self.methods.get(&key).cloned(), text) else {
            return Err(data_error(path, expected, &describe(d)));
        };
        match self.invoke(&c, None, vec![(None, text)], Span::default(), c.module) {
            Ok((Value::Data { ctor, fields, .. }, ..)) if ctor.ends_with("::Ok") => {
                Ok(fields.first().map_or_else(unit, |(_, b)| b.clone()))
            }
            _ => Err(data_error(path, expected, &describe(d))),
        }
    }

    /// `data.decode()` into `t`: the value, or a `Data.Error` at `path`.
    fn decode_value(&mut self, d: &Value<'a>, t: &Ty, path: &str) -> Result<Value<'a>, Value<'a>> {
        let shape = |expected: &str| Err(data_error(path, expected, &describe(d)));
        let (variant, payload) = match d {
            Value::Data { ctor, fields, .. } => (
                ctor.rsplit("::").next().unwrap_or("").to_string(),
                fields.first().map(|(_, x)| x.clone()),
            ),
            _ => return shape(&t.to_string()),
        };
        let Ty::Named(def, args) = t else {
            return shape(&t.to_string());
        };
        if def.0 == DATETIME {
            return match variant.as_str() {
                "Time" => Ok(payload.unwrap_or_else(unit)),
                "Text" => {
                    let parser = ("std.time::Time", "parse_rfc3339");
                    self.parsed_by(parser, payload, path, d, "Time.DateTime as RFC 3339")
                }
                _ => shape(&t.to_string()),
            };
        }
        if let (true, "Text", Some(Value::Str(s))) = (self.text_scalars, variant.as_str(), &payload)
        {
            let scalar = match def.0.as_str() {
                ty::INT => Some(BigInt::parse(s.trim()).map(normal)),
                ty::FLOAT => Some(float_text(s.trim()).map(Value::Float)),
                ty::BOOL => Some(match s.as_ref() {
                    "true" => Some(Value::Bool(true)),
                    "false" => Some(Value::Bool(false)),
                    _ => None,
                }),
                ty::OPTION if s.is_empty() => Some(Some(wrap(ty::OPTION, "None", None))),
                _ => None,
            };
            if let Some(v) = scalar {
                return v.map_or_else(|| shape(&t.to_string()), Ok);
            }
        }
        let arg = |i: usize| args.get(i).cloned().unwrap_or(Ty::Error);
        let items = |p: &Option<Value<'a>>| match p {
            Some(Value::List(xs)) => xs.iter().cloned().collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        match (def.0.as_str(), variant.as_str()) {
            (ty::INT, "Int")
            | (ty::BOOL, "Bool")
            | (ty::STRING, "Text")
            | (ty::BYTES, "Bytes")
            | (ty::FLOAT, "Float") => Ok(payload.unwrap_or_else(unit)),
            (ty::FLOAT, "Int") => Ok(Value::Float(match payload {
                Some(Value::Int(n)) => n as f64,
                Some(Value::Big(n)) => n.to_string().parse().unwrap_or(f64::INFINITY),
                _ => 0.0,
            })),
            (ty::BYTES, "Text") => {
                let parser = ("std.encoding::Base64", "decode");
                self.parsed_by(parser, payload, path, d, "Bytes as base64")
            }
            (ty::UNIT, "Null") => Ok(unit()),
            (ty::DATA, _) => Ok(d.clone()),
            (ty::OPTION, "Null") => Ok(wrap(ty::OPTION, "None", None)),
            (ty::OPTION, _) => Ok(wrap(
                ty::OPTION,
                "Some",
                Some(self.decode_value(d, &arg(0), path)?),
            )),
            (ty::LIST | ty::SET, "List") => {
                let mut out = Vec::new();
                for (i, x) in items(&payload).iter().enumerate() {
                    let v = self.decode_value(x, &arg(0), &format!("{path}[{i}]"))?;
                    if def.0 == ty::LIST || !out.contains(&v) {
                        out.push(v);
                    }
                }
                Ok(if def.0 == ty::LIST {
                    Value::List(Rc::new(out))
                } else {
                    Value::Set(Rc::new(out))
                })
            }
            (ty::MAP, "Table") if arg(0).is(ty::STRING) => {
                let mut out: Vec<(Value, Value)> = Vec::new();
                for e in items(&payload) {
                    let (key, value) = entry_parts(&e);
                    let v = self.decode_value(&value, &arg(1), &join(path, &key))?;
                    out.retain(|(k, _)| *k != text(&key));
                    out.push((text(&key), v));
                }
                Ok(Value::Map(Rc::new(out)))
            }
            (ty::MAP, "List") if !arg(0).is(ty::STRING) => {
                let mut out: Vec<(Value, Value)> = Vec::new();
                for (i, pair) in items(&payload).iter().enumerate() {
                    let at = format!("{path}[{i}]");
                    let kv = match pair {
                        Value::Data { ctor, fields, .. } if ctor.ends_with("::List") => {
                            items(&fields.first().map(|(_, x)| x.clone()))
                        }
                        _ => Vec::new(),
                    };
                    let [k, x] = kv.as_slice() else {
                        return Err(data_error(&at, "a [key, value] pair", &describe(pair)));
                    };
                    let k = self.decode_value(k, &arg(0), &format!("{at}[0]"))?;
                    let x = self.decode_value(x, &arg(1), &format!("{at}[1]"))?;
                    out.retain(|(k2, _)| *k2 != k);
                    out.push((k, x));
                }
                Ok(Value::Map(Rc::new(out)))
            }
            _ => match self.env.items.get(def) {
                Some(Item::Record { module, decl }) if variant == "Table" => {
                    let (module, decl) = (*module, *decl);
                    let map = self.env.subst_for(def, args);
                    let entries = items(&payload);
                    let fields = self.decode_fields(&entries, module, &decl.fields, &map, path)?;
                    let v = data(&def.0, &def.0, fields);
                    self.validate(v, module, &decl.fields, &decl.invariants, path)
                }
                Some(Item::Enum { module, decl }) => {
                    let (module, decl) = (*module, *decl);
                    let map = self.env.subst_for(def, args);
                    let owner = &def.0;
                    let name_of = |i: usize| decl.variants[i].name.name.clone();
                    let found = match (variant.as_str(), &payload) {
                        ("Text", Some(Value::Str(s))) => decl
                            .variants
                            .iter()
                            .position(|v| {
                                v.name.name == **s && matches!(v.payload, VariantPayload::Unit)
                            })
                            .map(|i| (i, None)),
                        ("Table", _) => match items(&payload).as_slice() {
                            [e] => {
                                let (key, value) = entry_parts(e);
                                decl.variants
                                    .iter()
                                    .position(|v| {
                                        v.name.name == key
                                            && !matches!(v.payload, VariantPayload::Unit)
                                    })
                                    .map(|i| (i, Some(value)))
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                    let Some((i, inner)) = found else {
                        return shape(&t.to_string());
                    };
                    let ctor = format!("{owner}::{}", name_of(i));
                    let at = join(path, &name_of(i));
                    match (&decl.variants[i].payload, inner) {
                        (VariantPayload::Unit, _) => Ok(data(&ctor, owner, Vec::new())),
                        (VariantPayload::Positional(pt), Some(inner)) => {
                            let pt = self.env.lower(module, pt).subst(&map);
                            let x = self.decode_value(&inner, &pt, &at)?;
                            Ok(data(&ctor, owner, vec![("0".to_string(), x)]))
                        }
                        (VariantPayload::Fields(fs), Some(inner)) => {
                            let entries = match &inner {
                                Value::Data {
                                    ctor: c, fields, ..
                                } if c.ends_with("::Table") => {
                                    items(&fields.first().map(|(_, x)| x.clone()))
                                }
                                other => {
                                    return Err(data_error(&at, "an object", &describe(other)));
                                }
                            };
                            let fields = self.decode_fields(&entries, module, fs, &map, &at)?;
                            let v = data(&ctor, owner, fields);
                            self.validate(v, module, fs, &[], &at)
                        }
                        _ => shape(&t.to_string()),
                    }
                }
                _ => shape(&t.to_string()),
            },
        }
    }

    /// The fields of a record or variant from a table's entries.
    fn decode_fields(
        &mut self,
        entries: &[Value<'a>],
        module: usize,
        fields: &'a [FieldDecl],
        map: &HashMap<String, Ty>,
        path: &str,
    ) -> Result<Vec<(String, Value<'a>)>, Value<'a>> {
        let mut out = Vec::new();
        for f in fields {
            let key = document_name(f);
            let at = join(path, &key);
            let ft = self.env.lower(module, &f.ty).subst(map);
            let found = entries.iter().map(entry_parts).find(|(k, _)| *k == key);
            let v = match found {
                Some((_, x)) => self.decode_value(&x, &ft, &at)?,
                None if ft.is(ty::OPTION) => wrap(ty::OPTION, "None", None),
                None => return Err(data_error(&at, self.src(module, f.ty.span), "nothing")),
            };
            out.push((f.name.name.clone(), v));
        }
        Ok(out)
    }

    /// A decoded record or variant, if its field refinements and invariants hold.
    fn validate(
        &mut self,
        v: Value<'a>,
        module: usize,
        fields: &'a [FieldDecl],
        invariants: &'a [Expr],
        path: &str,
    ) -> Result<Value<'a>, Value<'a>> {
        let Value::Data { fields: values, .. } = &v else {
            return Ok(v);
        };
        let mut frame = Frame {
            module,
            ..Frame::default()
        };
        for (f, (_, x)) in fields.iter().zip(values.iter()) {
            if self.refinement_of(&mut frame, &f.ty, x, "").is_err() {
                let expected = self.src(module, f.ty.span);
                return Err(data_error(
                    &join(path, &document_name(f)),
                    expected,
                    &x.to_string(),
                ));
            }
        }
        frame.self_value = Some(v.clone());
        for inv in invariants {
            if !matches!(self.truth(&mut frame, inv), Ok(true)) {
                let expected = format!("invariant `{}`", self.src(module, inv.span));
                return Err(data_error(path, &expected, &v.to_string()));
            }
        }
        Ok(v)
    }

    /// A function's `decreases` measure on entry: below its caller's when the
    /// call is recursive (blamed on the call), and at least 0.
    fn measure(
        &mut self,
        frame: &mut Frame<'a>,
        c: &Callable<'a>,
        d: &'a Expr,
        (caller, call_span): (usize, Span),
        pre_proved: bool,
    ) -> R<'a, Value<'a>> {
        let v = self.expr(frame, d)?;
        let text = self.src(c.module, d.span);
        let recursive = self
            .measures
            .last()
            .filter(|(sig, _)| std::ptr::eq(*sig, c.sig))
            .and_then(|(_, m)| m.clone());
        if let Some(before) = recursive
            && !pre_proved
            && !self.lower(&v, &before)
        {
            let message = format!(
                "`{}` must decrease `{text}`: it was {before} and this call gives {v}",
                c.sig.name.name
            );
            return fail(message, caller, call_span);
        }
        if !self.proved(c.module, d.span) && self.lower(&v, &Value::Int(0)) {
            let message = format!(
                "the measure `{text}` of `{}` is negative: {v}",
                c.sig.name.name
            );
            return fail(message, c.module, d.span);
        }
        Ok(v)
    }

    /// `a < b` on integers.
    fn lower(&self, a: &Value<'a>, b: &Value<'a>) -> bool {
        self.order(a, b) == std::cmp::Ordering::Less
    }

    /// Checks a loop's `decreases` at the start of an iteration: at least 0,
    /// and below its value at the start of the previous one.
    fn loop_measure(
        &mut self,
        f: &mut Frame<'a>,
        d: &'a Expr,
        previous: &mut Option<Value<'a>>,
    ) -> R<'a, ()> {
        let v = self.expr(f, d)?;
        if !self.proved(f.module, d.span) {
            let text = self.src(f.module, d.span);
            if self.lower(&v, &Value::Int(0)) {
                return fail(
                    format!("loop measure `{text}` is negative: {v}"),
                    f.module,
                    d.span,
                );
            }
            if let Some(before) = previous.as_ref()
                && !self.lower(&v, before)
            {
                let message =
                    format!("loop measure `{text}` does not decrease: it was {before}, then {v}");
                return fail(message, f.module, d.span);
            }
        }
        *previous = Some(v);
        Ok(())
    }

    fn loop_invariants(
        &mut self,
        f: &mut Frame<'a>,
        invariants: &'a [Expr],
        when: &str,
    ) -> R<'a, ()> {
        for inv in invariants {
            if !self.truth(f, inv)? {
                let text = self.src(f.module, inv.span);
                return fail(
                    format!("loop invariant `{text}` does not hold {when}"),
                    f.module,
                    inv.span,
                );
            }
        }
        Ok(())
    }

    fn truth(&mut self, f: &mut Frame<'a>, e: &'a Expr) -> R<'a, bool> {
        match self.expr(f, e)? {
            Value::Bool(b) => Ok(b),
            other => fail(format!("expected a Bool, found {other}"), f.module, e.span),
        }
    }

    /// Writes `v` into a place: a variable, a field of one, or `self`.
    fn assign(&mut self, f: &mut Frame<'a>, target: &'a Expr, v: Value<'a>) -> R<'a, ()> {
        let m = f.module;
        match &target.kind {
            ExprKind::Name(_) | ExprKind::SelfRef => {
                let Some(id) = self.def_at(m, target.span) else {
                    return fail("cannot assign here", m, target.span);
                };
                f.locals.insert(id.0, v);
                Ok(())
            }
            ExprKind::Field { base, name } => {
                let current = self.expr(f, base)?;
                let updated = self.set_field(m, &current, &name.name, v, target.span)?;
                self.invariants(&updated, m, target.span)?;
                self.assign(f, base, updated)
            }
            _ => fail("cannot assign here", m, target.span),
        }
    }

    /// `x = x.m(args)` (or `x.f = x.f.m(args)`) on a value method: the
    /// arguments first, then the receiver taken from its place, so a list,
    /// map or set nothing else holds is updated in place, as compiled code
    /// does. `None` when `value` is not such a call.
    fn update_of(
        &mut self,
        f: &mut Frame<'a>,
        target: &'a Expr,
        value: &'a Expr,
    ) -> R<'a, Option<Value<'a>>> {
        let m = f.module;
        let ExprKind::Call { callee, args } = &value.kind else {
            return Ok(None);
        };
        let ExprKind::Field { base, name } = &callee.kind else {
            return Ok(None);
        };
        if self.def_at(m, name.span).is_some()
            || self.type_owner(m, base).is_some()
            || !self.same_place(m, target, base)
        {
            return Ok(None);
        }
        let values = self.eval_args(f, args)?;
        let recv = self.take_place(f, base)?;
        let Some(callable) = self.method_for(&recv, &name.name) else {
            self.put_place(f, base, recv)?;
            return Ok(None);
        };
        let (ret, new_self, var_out) = self.invoke(&callable, Some(recv), values, value.span, m)?;
        if let Some(new_self) = new_self {
            self.assign(f, base, new_self)?;
        }
        self.write_back(f, args, callable.sig, var_out)?;
        Ok(Some(ret))
    }

    /// Whether two expressions name the same place: a variable, `self`, or
    /// the same field of the same place.
    fn same_place(&self, m: usize, a: &Expr, b: &Expr) -> bool {
        match (&a.kind, &b.kind) {
            (ExprKind::Name(_) | ExprKind::SelfRef, ExprKind::Name(_) | ExprKind::SelfRef) => {
                let (x, y) = (self.def_at(m, a.span), self.def_at(m, b.span));
                x.is_some() && x == y
            }
            (ExprKind::Field { base: p, name: n }, ExprKind::Field { base: q, name: o }) => {
                n.name == o.name && self.same_place(m, p, q)
            }
            _ => false,
        }
    }

    /// The value at a place, leaving `Unit` there until it is put back.
    fn take_place(&mut self, f: &mut Frame<'a>, place: &'a Expr) -> R<'a, Value<'a>> {
        let m = f.module;
        match &place.kind {
            ExprKind::Name(_) | ExprKind::SelfRef => {
                let Some(id) = self.def_at(m, place.span) else {
                    return fail("cannot assign here", m, place.span);
                };
                Ok(f.locals.insert(id.0, unit()).unwrap_or_else(unit))
            }
            ExprKind::Field { base, name } => {
                let record = self.take_place(f, base)?;
                let Value::Data {
                    ctor,
                    owner,
                    mut fields,
                } = record
                else {
                    self.put_place(f, base, record)?;
                    return fail("cannot assign here", m, place.span);
                };
                let slot = Rc::make_mut(&mut fields)
                    .iter_mut()
                    .find(|(n, _)| *n == name.name)
                    .map(|(_, v)| std::mem::replace(v, unit()));
                self.put_place(
                    f,
                    base,
                    Value::Data {
                        ctor,
                        owner,
                        fields,
                    },
                )?;
                slot.map_or_else(|| fail("cannot assign here", m, place.span), Ok)
            }
            _ => fail("cannot assign here", m, place.span),
        }
    }

    /// Puts a value back at a place, without the checks of an assignment.
    fn put_place(&mut self, f: &mut Frame<'a>, place: &'a Expr, v: Value<'a>) -> R<'a, ()> {
        let m = f.module;
        match &place.kind {
            ExprKind::Name(_) | ExprKind::SelfRef => {
                let Some(id) = self.def_at(m, place.span) else {
                    return fail("cannot assign here", m, place.span);
                };
                f.locals.insert(id.0, v);
                Ok(())
            }
            ExprKind::Field { base, name } => {
                let record = self.take_place(f, base)?;
                let updated = self.set_field(m, &record, &name.name, v, place.span)?;
                drop(record);
                self.put_place(f, base, updated)
            }
            _ => fail("cannot assign here", m, place.span),
        }
    }

    fn set_field(
        &self,
        m: usize,
        record: &Value<'a>,
        field: &str,
        v: Value<'a>,
        span: Span,
    ) -> R<'a, Value<'a>> {
        let Value::Data {
            ctor,
            owner,
            fields,
        } = record
        else {
            return fail(format!("{record} has no field `{field}`"), m, span);
        };
        let mut fields = (**fields).clone();
        match fields.iter_mut().find(|(n, _)| n == field) {
            Some(slot) => slot.1 = v,
            None => return fail(format!("{record} has no field `{field}`"), m, span),
        }
        Ok(Value::Data {
            ctor: ctor.clone(),
            owner: owner.clone(),
            fields: Rc::new(fields),
        })
    }

    // ------------------------------------------------------------ expressions

    fn expr(&mut self, f: &mut Frame<'a>, e: &'a Expr) -> R<'a, Value<'a>> {
        let m = f.module;
        self.tick(m, e.span)?;
        match &e.kind {
            ExprKind::Lit(Lit::Int(t)) => {
                int_literal(t).map_or_else(|| fail("malformed integer literal", m, e.span), Ok)
            }
            ExprKind::Lit(Lit::Float(t)) => {
                Ok(Value::Float(t.replace('_', "").parse().unwrap_or(f64::NAN)))
            }
            ExprKind::Lit(Lit::Str(s)) => Ok(Value::Str(Rc::from(s.as_str()))),
            ExprKind::Lit(Lit::Bool(b)) => Ok(Value::Bool(*b)),
            ExprKind::Interpolated(parts) => {
                let mut out = String::new();
                for part in parts {
                    match part {
                        StrPart::Text(t) => out.push_str(t),
                        StrPart::Expr(e) => out.push_str(&self.expr(f, e)?.to_string()),
                    }
                }
                Ok(Value::Str(Rc::from(out.as_str())))
            }
            ExprKind::Name(_) => self.name(f, e.span),
            ExprKind::SelfRef => match self.def_at(m, e.span) {
                Some(id) if id.0.starts_with("local:") => self.local(f, &id.0, e.span),
                _ => f
                    .self_value
                    .clone()
                    .map_or_else(|| fail("no `self` here", m, e.span), Ok),
            },
            ExprKind::Hole(name) => {
                let hole = name.as_deref().map_or("?".to_string(), |n| format!("?{n}"));
                fail(format!("reached the unfilled hole `{hole}`"), m, e.span)
            }
            ExprKind::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.expr(f, item)?);
                }
                Ok(Value::List(Rc::new(out)))
            }
            ExprKind::Unary { op, operand } => {
                let v = self.expr(f, operand)?;
                match (op, v) {
                    (UnaryOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
                    (UnaryOp::Neg, v @ (Value::Int(_) | Value::Big(_))) => {
                        Ok(normal(big_of(&v).expect("an integer").neg()))
                    }
                    (UnaryOp::Neg, Value::Float(x)) => Ok(Value::Float(-x)),
                    (_, v) => fail(format!("bad operand {v}"), m, e.span),
                }
            }
            ExprKind::Binary { op, lhs, rhs } => self.binary(f, *op, lhs, rhs, e.span),
            ExprKind::Call { callee, args } => self.call(f, e, callee, args),
            ExprKind::Field { base, name } => {
                if self.def_at(m, name.span).is_some() {
                    return self.name(f, name.span);
                }
                let v = self.expr(f, base)?;
                match &v {
                    Value::Data { fields, .. } => {
                        match fields.iter().find(|(n, _)| *n == name.name) {
                            Some((_, x)) => Ok(x.clone()),
                            None => fail(format!("{v} has no field `{}`", name.name), m, name.span),
                        }
                    }
                    _ => fail(format!("{v} has no field `{}`", name.name), m, name.span),
                }
            }
            ExprKind::Try(inner) => {
                let v = self.expr(f, inner)?;
                match ctor_name(&v) {
                    Some("Ok" | "Some") => Ok(payload(&v).unwrap_or_else(unit)),
                    Some("Err" | "None") => Err(Flow::Return(v)),
                    _ => fail(format!("`?` on {v}"), m, e.span),
                }
            }
            ExprKind::Record { ctor, fields } => self.record(f, ctor, fields, e.span),
            ExprKind::With { base, fields } => {
                let mut v = self.expr(f, base)?;
                for fi in fields {
                    let x = self.expr(f, &fi.value)?;
                    v = self.set_field(m, &v, &fi.name.name, x, fi.name.span)?;
                }
                self.field_refinements(&v, m, e.span)?;
                self.invariants(&v, m, e.span)?;
                Ok(v)
            }
            ExprKind::If {
                branches,
                else_block,
            } => {
                for b in branches {
                    if self.truth(f, &b.cond)? {
                        return self.block(f, &b.body);
                    }
                }
                match else_block {
                    Some(b) => self.block(f, b),
                    None => Ok(unit()),
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                let v = self.expr(f, scrutinee)?;
                for arm in arms {
                    let mut bound = Vec::new();
                    if !self.matches(m, &arm.pattern, &v, &mut bound) {
                        continue;
                    }
                    for (id, x) in bound {
                        f.locals.insert(id, x);
                    }
                    if let Some(g) = &arm.guard
                        && !self.truth(f, g)?
                    {
                        continue;
                    }
                    return self.block(f, &arm.body);
                }
                fail(format!("no `case` matches {v}"), m, e.span)
            }
            ExprKind::Lambda { params, body, .. } => Ok(Value::Closure(Rc::new(Closure {
                module: m,
                params: params
                    .iter()
                    .map(|p| format!("local:{}", p.name.span.lo))
                    .collect(),
                body,
                captured: f.locals.clone(),
            }))),
            ExprKind::Error => fail("broken expression", m, e.span),
        }
    }

    fn local(&self, f: &Frame<'a>, id: &str, span: Span) -> R<'a, Value<'a>> {
        f.locals.get(id).cloned().map_or_else(
            || fail("variable used before it has a value", f.module, span),
            Ok,
        )
    }

    fn name(&mut self, f: &mut Frame<'a>, span: Span) -> R<'a, Value<'a>> {
        let m = f.module;
        let Some(def) = self.def_at(m, span) else {
            return fail("unresolved name", m, span);
        };
        if def.0.starts_with("local:") {
            return self.local(f, &def.0, span);
        }
        if def.0 == "builtin::result" {
            return f
                .result
                .clone()
                .map_or_else(|| fail("`result` outside `ensures`", m, span), Ok);
        }
        match self.env.items.get(&def) {
            Some(Item::Fn { .. }) => Ok(Value::FnItem(def)),
            Some(Item::Const { module, decl }) => {
                if let Some(v) = self.consts.get(&def) {
                    return Ok(v.clone());
                }
                let mut cf = Frame {
                    module: *module,
                    ..Frame::default()
                };
                let v = self.expr(&mut cf, &decl.value)?;
                self.consts.insert(def, v.clone());
                Ok(v)
            }
            Some(Item::Variant {
                enum_id,
                decl,
                index,
                ..
            }) => match decl.variants[*index].payload {
                VariantPayload::Unit => Ok(data(&def.0, &enum_id.0, Vec::new())),
                _ => Ok(Value::Ctor(def)),
            },
            _ => fail(format!("`{}` is not a value", short(&def.0)), m, span),
        }
    }

    fn binary(
        &mut self,
        f: &mut Frame<'a>,
        op: BinOp,
        lhs: &'a Expr,
        rhs: &'a Expr,
        span: Span,
    ) -> R<'a, Value<'a>> {
        let m = f.module;
        match op {
            BinOp::And => return Ok(Value::Bool(self.truth(f, lhs)? && self.truth(f, rhs)?)),
            BinOp::Or => return Ok(Value::Bool(self.truth(f, lhs)? || self.truth(f, rhs)?)),
            BinOp::Implies => return Ok(Value::Bool(!self.truth(f, lhs)? || self.truth(f, rhs)?)),
            _ => {}
        }
        let (a, b) = (self.expr(f, lhs)?, self.expr(f, rhs)?);
        self.apply_binary(op, a, b, m, span)
    }

    /// A binary operator other than `and`, `or` and `=>` on two values.
    fn apply_binary(
        &mut self,
        op: BinOp,
        a: Value<'a>,
        b: Value<'a>,
        m: usize,
        span: Span,
    ) -> R<'a, Value<'a>> {
        use Value::{Bool, Float, Int, Str};
        let v = match (op, &a, &b) {
            (BinOp::Eq, _, _) => Bool(a == b),
            (BinOp::Ne, _, _) => Bool(a != b),
            (BinOp::Range, Int(x), Int(y)) => Value::Range(*x, *y),
            (BinOp::Range, Int(_) | Value::Big(_), Int(_) | Value::Big(_)) => {
                return fail(RANGE_TOO_LARGE, m, span);
            }
            (BinOp::Add, Str(x), Str(y)) => Str(Rc::from(format!("{x}{y}").as_str())),
            (_, Int(x), Int(y)) => {
                let (x, y) = (*x, *y);
                let checked = match op {
                    BinOp::Add => x.checked_add(y),
                    BinOp::Sub => x.checked_sub(y),
                    BinOp::Mul => x.checked_mul(y),
                    BinOp::Div | BinOp::Rem if y == 0 => return fail("division by zero", m, span),
                    BinOp::Div => x.checked_div(y),
                    BinOp::Rem => x.checked_rem(y),
                    BinOp::Lt => return Ok(Bool(x < y)),
                    BinOp::Le => return Ok(Bool(x <= y)),
                    BinOp::Gt => return Ok(Bool(x > y)),
                    BinOp::Ge => return Ok(Bool(x >= y)),
                    _ => return fail("bad operands", m, span),
                };
                match checked {
                    Some(n) => Int(n),
                    None => return self.big_arith(op, &a, &b, m, span),
                }
            }
            (_, Int(_) | Value::Big(_), Int(_) | Value::Big(_)) => {
                return self.big_arith(op, &a, &b, m, span);
            }
            (_, Float(x), Float(y)) => match op {
                BinOp::Add => Float(x + y),
                BinOp::Sub => Float(x - y),
                BinOp::Mul => Float(x * y),
                BinOp::Div => Float(x / y),
                BinOp::Rem => Float(x % y),
                BinOp::Lt => Bool(x < y),
                BinOp::Le => Bool(x <= y),
                BinOp::Gt => Bool(x > y),
                BinOp::Ge => Bool(x >= y),
                _ => return fail("bad operands", m, span),
            },
            (_, Str(x), Str(y)) => match op {
                BinOp::Lt => Bool(x < y),
                BinOp::Le => Bool(x <= y),
                BinOp::Gt => Bool(x > y),
                BinOp::Ge => Bool(x >= y),
                _ => return fail("bad operands", m, span),
            },
            _ => return fail(format!("bad operands {a} and {b}"), m, span),
        };
        Ok(v)
    }

    /// Integer arithmetic past 128 bits.
    fn big_arith(
        &self,
        op: BinOp,
        a: &Value<'a>,
        b: &Value<'a>,
        m: usize,
        span: Span,
    ) -> R<'a, Value<'a>> {
        let (Some(x), Some(y)) = (big_of(a), big_of(b)) else {
            return fail("bad operands", m, span);
        };
        let v = match op {
            BinOp::Add => normal(x.add(&y)),
            BinOp::Sub => normal(x.sub(&y)),
            BinOp::Mul => normal(x.mul(&y)),
            BinOp::Div | BinOp::Rem => match x.div_rem(&y) {
                Some((q, r)) => normal(if op == BinOp::Div { q } else { r }),
                None => return fail("division by zero", m, span),
            },
            _ => match compare(op, a, b) {
                Some(result) => Value::Bool(result),
                None => return fail("bad operands", m, span),
            },
        };
        Ok(v)
    }

    fn record(
        &mut self,
        f: &mut Frame<'a>,
        ctor: &'a Expr,
        fields: &'a [FieldInit],
        span: Span,
    ) -> R<'a, Value<'a>> {
        let m = f.module;
        let ctor_span = match &ctor.kind {
            ExprKind::Field { name, .. } => name.span,
            _ => ctor.span,
        };
        let Some(def) = self.def_at(m, ctor_span) else {
            return fail("unknown constructor", m, span);
        };
        let owner = match self.env.items.get(&def) {
            Some(Item::Variant { enum_id, .. }) => enum_id.0.clone(),
            _ => def.0.clone(),
        };
        let order: Vec<String> = self
            .env
            .fields(&def)
            .unwrap_or_default()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        let mut values = Vec::new();
        for name in &order {
            let Some(fi) = fields.iter().find(|fi| fi.name.name == *name) else {
                return fail(format!("missing field `{name}`"), m, span);
            };
            values.push((name.clone(), self.expr(f, &fi.value)?));
        }
        let v = data(&def.0, &owner, values);
        self.field_refinements(&v, m, span)?;
        self.invariants(&v, m, span)?;
        Ok(v)
    }

    // ------------------------------------------------------------ patterns

    fn matches(
        &mut self,
        m: usize,
        p: &'a Pattern,
        v: &Value<'a>,
        bound: &mut Vec<(String, Value<'a>)>,
    ) -> bool {
        match &p.kind {
            PatternKind::Wildcard | PatternKind::Error => true,
            PatternKind::Binding(_) => {
                bound.push((format!("local:{}", p.span.lo), v.clone()));
                true
            }
            PatternKind::Lit { negative, lit } => {
                let expected = match lit {
                    Lit::Int(t) => int_literal(t)
                        .and_then(|v| big_of(&v))
                        .map(|n| normal(if *negative { n.neg() } else { n })),
                    Lit::Float(t) => t
                        .replace('_', "")
                        .parse::<f64>()
                        .ok()
                        .map(|x| Value::Float(if *negative { -x } else { x })),
                    Lit::Str(s) => Some(Value::Str(Rc::from(s.as_str()))),
                    Lit::Bool(b) => Some(Value::Bool(*b)),
                };
                expected.as_ref() == Some(v)
            }
            PatternKind::Ctor { path, payload } => {
                let Some(def) = path.last().and_then(|i| self.def_at(m, i.span)) else {
                    return false;
                };
                let Value::Data { ctor, fields, .. } = v else {
                    return false;
                };
                if **ctor != *def.0 {
                    return false;
                }
                match payload {
                    CtorPayload::None => true,
                    CtorPayload::Positional(inner) => match fields.iter().find(|(n, _)| n == "0") {
                        Some((_, x)) => self.matches(m, inner, x, bound),
                        None => false,
                    },
                    CtorPayload::Fields { fields: pats, .. } => pats.iter().all(|fp| match fields
                        .iter()
                        .find(|(n, _)| *n == fp.name.name)
                    {
                        Some((_, x)) => self.matches(m, &fp.pattern, x, bound),
                        None => false,
                    }),
                }
            }
        }
    }

    // ------------------------------------------------------------ calls

    fn call(
        &mut self,
        f: &mut Frame<'a>,
        e: &'a Expr,
        callee: &'a Expr,
        args: &'a [Arg],
    ) -> R<'a, Value<'a>> {
        let m = f.module;
        let target_span = match &callee.kind {
            ExprKind::Name(_) => Some(callee.span),
            ExprKind::Field { name, .. } => Some(name.span),
            _ => None,
        };
        if let Some(def) = target_span.and_then(|s| self.def_at(m, s)) {
            if def.0 == "builtin::old" {
                if let Some(v) = f.olds.get(&e.span) {
                    return Ok(v.clone());
                }
                return match args {
                    [arg] => self.expr(f, &arg.value),
                    _ => fail("`old` takes one argument", m, e.span),
                };
            }
            if let Some(Item::Fn { module, sig }) = self.env.items.get(&def) {
                let body = self.fn_body(&def);
                let callable = Callable {
                    module: *module,
                    sig,
                    body,
                    owner: String::new(),
                };
                let values = self.eval_args(f, args)?;
                let (ret, _, var_out) = self.invoke(&callable, None, values, e.span, m)?;
                self.write_back(f, args, sig, var_out)?;
                return Ok(ret);
            }
        }
        if let ExprKind::Field { base, name } = &callee.kind
            && self.def_at(m, name.span).is_none()
        {
            if let Some(owner) = self.type_owner(m, base) {
                let Some(callable) = self.methods.get(&(owner.clone(), name.name.clone())) else {
                    return fail(
                        format!("no method `{}` on `{}`", name.name, short(&owner)),
                        m,
                        name.span,
                    );
                };
                let callable = Callable {
                    module: callable.module,
                    sig: callable.sig,
                    body: callable.body,
                    owner: callable.owner.clone(),
                };
                let values = self.eval_args(f, args)?;
                let (ret, _, var_out) = self.invoke(&callable, None, values, e.span, m)?;
                self.write_back(f, args, callable.sig, var_out)?;
                return Ok(ret);
            }
            let recv = self.expr(f, base)?;
            if let Some(callable) = self.method_for(&recv, &name.name) {
                let values = self.eval_args(f, args)?;
                let var_self = callable
                    .sig
                    .params
                    .iter()
                    .any(|p| matches!(p, Param::VarSelf(_)));
                // The method gets the place's value to itself until it is written back.
                let recv = if var_self
                    && matches!(
                        base.kind,
                        ExprKind::Name(_) | ExprKind::SelfRef | ExprKind::Field { .. }
                    ) {
                    drop(recv);
                    self.take_place(f, base)?
                } else {
                    recv
                };
                let (ret, new_self, var_out) =
                    self.invoke(&callable, Some(recv), values, e.span, m)?;
                if let Some(new_self) = new_self {
                    self.assign(f, base, new_self)?;
                }
                self.write_back(f, args, callable.sig, var_out)?;
                return Ok(ret);
            }
            if let Value::Data { fields, .. } = &recv
                && let Some((_, fv)) = fields.iter().find(|(n, _)| *n == name.name)
            {
                let fv = fv.clone();
                let values = self.eval_args(f, args)?;
                return self.apply(fv, values.into_iter().map(|(_, v)| v).collect(), e.span, m);
            }
            return fail(format!("no method `{}` on {recv}", name.name), m, name.span);
        }
        let fv = self.expr(f, callee)?;
        let values = self.eval_args(f, args)?;
        self.apply(fv, values.into_iter().map(|(_, v)| v).collect(), e.span, m)
    }

    fn fn_body(&self, def: &DefId) -> Option<&'a Block> {
        let (module_name, name) = def.0.split_once("::")?;
        let m = self
            .env
            .module_names
            .iter()
            .position(|n| n == module_name)?;
        self.env.modules[m]
            .ast
            .decls
            .iter()
            .find_map(|d| match &d.kind {
                DeclKind::Fn(f) if f.sig.name.name == name => Some(&f.body),
                _ => None,
            })
    }

    /// The type a static call is made on (`List` in `List.empty()`).
    fn type_owner(&self, m: usize, base: &Expr) -> Option<String> {
        let span = match &base.kind {
            ExprKind::Name(_) => base.span,
            ExprKind::Field { name, .. } => name.span,
            _ => return None,
        };
        let def = self.def_at(m, span)?;
        match self.env.items.get(&def)? {
            Item::Alias { module, decl } => match self.env.lower(*module, &decl.ty) {
                Ty::Named(d, _) => Some(d.0),
                _ => None,
            },
            Item::Record { .. }
            | Item::Enum { .. }
            | Item::Extern { .. }
            | Item::Interface { .. } => Some(def.0),
            _ => None,
        }
    }

    /// The method `name` for a value, dispatched on the value's runtime type.
    fn method_for(&self, v: &Value<'a>, name: &str) -> Option<Callable<'a>> {
        let owner: &str = match v {
            Value::Int(_) | Value::Big(_) => ty::INT,
            Value::Float(_) => ty::FLOAT,
            Value::Bool(_) => ty::BOOL,
            Value::Str(_) => ty::STRING,
            Value::Bytes(_) => ty::BYTES,
            Value::List(_) => ty::LIST,
            Value::Map(_) => ty::MAP,
            Value::Set(_) => ty::SET,
            Value::Range(..) => ty::RANGE,
            Value::Cap(id, _) => id,
            Value::Data { owner, .. } => owner,
            _ => return None,
        };
        let Some(c) = self.methods.get(&(owner.to_string(), name.to_string())) else {
            return self.derived_method(v, name);
        };
        Some(Callable {
            module: c.module,
            sig: c.sig,
            body: c.body,
            owner: c.owner.clone(),
        })
    }

    /// `compare` on a record, enum or list, which get `Ord` from their fields
    /// (D113): the interface's method, run by the structural builtin.
    fn derived_method(&self, v: &Value<'a>, name: &str) -> Option<Callable<'a>> {
        if !matches!(
            v,
            Value::Data { .. } | Value::List(_) | Value::Map(_) | Value::Set(_)
        ) {
            return None;
        }
        for iface in crate::types::env::DERIVED {
            let Some(Item::Interface { module, decl }) =
                self.env.items.get(&DefId(iface.to_string()))
            else {
                continue;
            };
            if let Some(sig) = decl.methods.iter().find(|s| s.name.name == name) {
                return Some(Callable {
                    module: *module,
                    sig,
                    body: None,
                    owner: iface.to_string(),
                });
            }
        }
        None
    }

    /// What `hash` gives: FNV-1a (64 bits) over the value's encoding, kept
    /// to 62 bits. The compiled runtime encodes values the same way.
    fn hash(&self, v: &Value<'a>) -> i128 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        self.hash_into(v, &mut h);
        i128::from(h & ((1 << 62) - 1))
    }

    fn hash_into(&self, v: &Value<'a>, h: &mut u64) {
        let feed = |h: &mut u64, bytes: &[u8]| {
            for b in bytes {
                *h ^= u64::from(*b);
                *h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        match v {
            Value::Int(_) | Value::Big(_) => {
                feed(h, b"i");
                feed(h, v.to_string().as_bytes());
            }
            Value::Str(s) => {
                feed(h, b"s");
                feed(h, &(s.len() as u64).to_le_bytes());
                feed(h, s.as_bytes());
            }
            Value::Bool(b) => feed(h, &[b'b', u8::from(*b)]),
            Value::Bytes(b) => {
                feed(h, b"y");
                feed(h, &(b.len() as u64).to_le_bytes());
                feed(h, b);
            }
            Value::Float(x) => {
                let x = if *x == 0.0 { 0.0f64 } else { *x };
                feed(h, b"f");
                feed(h, &x.to_bits().to_le_bytes());
            }
            Value::List(items) => {
                feed(h, b"l");
                feed(h, &(items.len() as u64).to_le_bytes());
                for x in items.iter() {
                    self.hash_into(x, h);
                }
            }
            Value::Data { ctor, fields, .. } => {
                let index = match self.env.items.get(&DefId(ctor.to_string())) {
                    Some(Item::Variant { index, .. }) => *index as u64,
                    _ => 0,
                };
                feed(h, b"d");
                feed(h, &index.to_le_bytes());
                for (_, x) in fields.iter() {
                    self.hash_into(x, h);
                }
            }
            _ => {}
        }
    }

    /// The order `compare` gives: numbers by value, floats by IEEE
    /// totalOrder, text by bytes, lists item by item, records field by field
    /// and enums by variant, then fields.
    fn order(&self, a: &Value<'a>, b: &Value<'a>) -> std::cmp::Ordering {
        use Value::*;
        use std::cmp::Ordering::Equal;
        let variant = |ctor: &str| match self.env.items.get(&DefId(ctor.to_string())) {
            Some(Item::Variant { index, .. }) => *index,
            _ => 0,
        };
        match (a, b) {
            (Int(x), Int(y)) => x.cmp(y),
            (Int(_) | Big(_), Int(_) | Big(_)) => big_of(a).cmp(&big_of(b)),
            (Float(x), Float(y)) => x.total_cmp(y),
            (Bool(x), Bool(y)) => x.cmp(y),
            (Str(x), Str(y)) => x.as_bytes().cmp(y.as_bytes()),
            (Bytes(x), Bytes(y)) => x.cmp(y),
            (List(xs), List(ys)) => xs
                .iter()
                .zip(ys.iter())
                .map(|(x, y)| self.order(x, y))
                .find(|o| *o != Equal)
                .unwrap_or_else(|| xs.len().cmp(&ys.len())),
            (
                Data {
                    ctor: c, fields: f, ..
                },
                Data {
                    ctor: d, fields: g, ..
                },
            ) => variant(c).cmp(&variant(d)).then_with(|| {
                f.iter()
                    .zip(g.iter())
                    .map(|((_, x), (_, y))| self.order(x, y))
                    .find(|o| *o != Equal)
                    .unwrap_or(Equal)
            }),
            _ => Equal,
        }
    }

    fn eval_args(
        &mut self,
        f: &mut Frame<'a>,
        args: &'a [Arg],
    ) -> R<'a, Vec<(Option<&'a str>, Value<'a>)>> {
        let mut out = Vec::with_capacity(args.len());
        for a in args {
            out.push((
                a.label.as_ref().map(|l| l.name.as_str()),
                self.expr(f, &a.value)?,
            ));
        }
        Ok(out)
    }

    /// Writes the final value of each `var` parameter back into the argument's place.
    fn write_back(
        &mut self,
        f: &mut Frame<'a>,
        args: &'a [Arg],
        sig: &FnSig,
        var_out: Vec<(String, Value<'a>)>,
    ) -> R<'a, ()> {
        for (param, v) in var_out {
            let named: Vec<&str> = sig
                .params
                .iter()
                .filter_map(|p| match p {
                    Param::Named { name, .. } => Some(name.name.as_str()),
                    _ => None,
                })
                .collect();
            let arg = args.iter().enumerate().find(|(i, a)| match &a.label {
                Some(l) => l.name == param,
                None => named.get(*i) == Some(&param.as_str()),
            });
            if let Some((_, a)) = arg {
                self.assign(f, &a.value, v)?;
            }
        }
        Ok(())
    }

    fn apply(
        &mut self,
        fv: Value<'a>,
        args: Vec<Value<'a>>,
        span: Span,
        m: usize,
    ) -> R<'a, Value<'a>> {
        match fv {
            Value::Closure(c) => {
                if c.params.len() != args.len() {
                    return fail("wrong number of arguments", m, span);
                }
                let mut frame = Frame {
                    module: c.module,
                    locals: c.captured.clone(),
                    ..Frame::default()
                };
                for (id, v) in c.params.iter().zip(args) {
                    frame.locals.insert(id.clone(), v);
                }
                self.enter(m, span)?;
                // A lambda's calls are not its enclosing function's own.
                self.measures.push((std::ptr::null(), None));
                let inherited = self.substs.last().cloned().unwrap_or_default();
                self.substs.push(inherited);
                let r = match self.block(&mut frame, c.body) {
                    Ok(v) | Err(Flow::Return(v)) => Ok(v),
                    Err(other) => Err(other),
                };
                self.substs.pop();
                self.measures.pop();
                self.depth -= 1;
                r
            }
            Value::FnItem(def) => {
                let Some(Item::Fn { module, sig }) = self.env.items.get(&def) else {
                    return fail("not a function", m, span);
                };
                let callable = Callable {
                    module: *module,
                    sig,
                    body: self.fn_body(&def),
                    owner: String::new(),
                };
                let values = args.into_iter().map(|v| (None, v)).collect();
                Ok(self.invoke(&callable, None, values, span, m)?.0)
            }
            Value::Ctor(def) => {
                let owner = match self.env.items.get(&def) {
                    Some(Item::Variant { enum_id, .. }) => enum_id.0.clone(),
                    _ => def.0.clone(),
                };
                let fields = args
                    .into_iter()
                    .take(1)
                    .map(|v| ("0".to_string(), v))
                    .collect();
                Ok(data(&def.0, &owner, fields))
            }
            other => fail(format!("{other} is not a function"), m, span),
        }
    }

    fn enter(&mut self, m: usize, span: Span) -> R<'a, ()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return fail("recursion too deep", m, span);
        }
        Ok(())
    }

    /// Calls a function or method with its contracts. Returns its result, the
    /// final `self` of a `var self` method, and the final `var` parameters.
    #[allow(clippy::type_complexity)]
    fn invoke(
        &mut self,
        c: &Callable<'a>,
        mut recv: Option<Value<'a>>,
        args: Vec<(Option<&str>, Value<'a>)>,
        call_span: Span,
        caller: usize,
    ) -> R<'a, (Value<'a>, Option<Value<'a>>, Vec<(String, Value<'a>)>)> {
        let mut frame = Frame {
            module: c.module,
            ..Frame::default()
        };
        let named: Vec<(&'a Ident, &'a Type, bool)> = c
            .sig
            .params
            .iter()
            .filter_map(|p| match p {
                Param::Named { name, ty, mutable } => Some((name, ty, *mutable)),
                _ => None,
            })
            .collect();
        let mut self_id = None;
        for p in &c.sig.params {
            if let Param::SelfParam(span) | Param::VarSelf(span) = p {
                let id = format!("local:{}", span.lo);
                if let Some(r) = recv.take() {
                    frame.locals.insert(id.clone(), r);
                }
                if matches!(p, Param::VarSelf(_)) {
                    self_id = Some(id);
                }
            }
        }
        let pre_proved = self.proved(caller, call_span);
        let mut positional = named.iter();
        for (label, v) in args {
            let slot = match label {
                Some(l) => named.iter().find(|(n, _, _)| n.name == l),
                None => positional.next(),
            };
            let Some((name, ty, _)) = slot else {
                return fail("argument without a parameter", caller, call_span);
            };
            if !pre_proved {
                self.refinement_of(&mut frame, ty, &v, &format!("`{}`", name.name))
                    .map_err(|e| self.blame_caller(e, caller, call_span))?;
            }
            frame.locals.insert(format!("local:{}", name.span.lo), v);
        }
        for r in c.sig.requires.iter().filter(|_| !pre_proved) {
            if !self.truth(&mut frame, r)? {
                let text = self.src(c.module, r.span);
                return fail(
                    format!(
                        "`{}` requires `{text}`, which this call violates",
                        c.sig.name.name
                    ),
                    caller,
                    call_span,
                );
            }
        }
        let measure = match &c.sig.decreases {
            Some(d) => Some(self.measure(&mut frame, c, d, (caller, call_span), pre_proved)?),
            None => None,
        };
        for e in &c.sig.ensures {
            self.collect_olds(&mut frame, e)?;
        }
        self.enter(caller, call_span)?;
        self.measures.push((c.sig as *const FnSig, measure));
        let subst = self.call_subst(c, caller, call_span);
        self.substs.push(subst);
        let ret = match c.body {
            Some(body) => match self.block(&mut frame, body) {
                Ok(v) | Err(Flow::Return(v)) => Ok(v),
                Err(other) => Err(other),
            },
            None => self.builtin(&c.owner, &c.sig.name.name, &mut frame, c, call_span, caller),
        };
        self.substs.pop();
        self.measures.pop();
        self.depth -= 1;
        let ret = ret?;
        if let Some(t) = &c.sig.ret
            && !self.proved(c.module, t.span)
        {
            self.refinement_of(&mut frame, t, &ret, "the result")?;
        }
        frame.result = Some(ret.clone());
        for e in &c.sig.ensures {
            if self.proved(c.module, e.span) {
                continue;
            }
            if !self.truth(&mut frame, e)? {
                let text = self.src(c.module, e.span);
                return fail(
                    format!(
                        "`{}` promises `{text}`, but the result is {ret}",
                        c.sig.name.name
                    ),
                    c.module,
                    e.span,
                );
            }
        }
        let new_self = self_id.and_then(|id| frame.locals.get(&id).cloned());
        let var_out = named
            .iter()
            .filter(|(_, _, mutable)| *mutable)
            .filter_map(|(n, _, _)| {
                frame
                    .locals
                    .get(&format!("local:{}", n.span.lo))
                    .map(|v| (n.name.clone(), v.clone()))
            })
            .collect();
        Ok((ret, new_self, var_out))
    }

    /// A refinement violated by an argument is the caller's fault: point there.
    fn blame_caller(&self, flow: Flow<'a>, caller: usize, span: Span) -> Flow<'a> {
        match flow {
            Flow::Fail(f) => Flow::Fail(Failure {
                message: f.message,
                module: caller,
                span,
            }),
            other => other,
        }
    }

    /// Evaluates every `old(e)` of an `ensures` clause before the body runs.
    fn collect_olds(&mut self, f: &mut Frame<'a>, e: &'a Expr) -> R<'a, ()> {
        let mut olds = Vec::new();
        find_olds(self.env, f.module, e, &mut olds);
        for call in olds {
            if let ExprKind::Call { args, .. } = &call.kind
                && let [arg] = args.as_slice()
            {
                let v = self.expr(f, &arg.value)?;
                f.olds.insert(call.span, v);
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ refinements and invariants

    fn refinement_of(
        &mut self,
        f: &mut Frame<'a>,
        t: &'a Type,
        v: &Value<'a>,
        what: &str,
    ) -> R<'a, ()> {
        match &t.kind {
            TypeKind::Refined { base, refinement } => {
                self.refinement_of(f, base, v, what)?;
                if !self.holds(f, refinement, v)? {
                    let text = self.src(f.module, refinement.span);
                    return fail(
                        format!("{what} must satisfy `{text}`, but it is {v}"),
                        f.module,
                        refinement.span,
                    );
                }
            }
            TypeKind::Named { path, args } => {
                let def = path
                    .iter()
                    .rev()
                    .find_map(|i| self.env.def_at(f.module, i.span))
                    .cloned();
                if let Some(Item::Alias { module, decl }) =
                    def.as_ref().and_then(|d| self.env.items.get(d))
                {
                    let saved = std::mem::replace(&mut f.module, *module);
                    let r = self.refinement_of(f, &decl.ty, v, what);
                    f.module = saved;
                    return r;
                }
                if args.iter().any(|a| self.refines(f.module, a, 0)) {
                    for (arg, x) in self.argument_values(args, v) {
                        self.refinement_of(f, arg, &x, what)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether a type has a refinement anywhere, aliases included: only then
    /// must its contents be walked (a `List<Int>` needs no look at its items).
    fn refines(&self, module: usize, t: &Type, depth: usize) -> bool {
        match &t.kind {
            TypeKind::Refined { .. } => true,
            _ if depth > 32 => true,
            TypeKind::Named { path, args } => {
                let def = path
                    .iter()
                    .rev()
                    .find_map(|i| self.env.def_at(module, i.span));
                if let Some(Item::Alias { module: m, decl }) =
                    def.and_then(|d| self.env.items.get(d))
                    && self.refines(*m, &decl.ty, depth + 1)
                {
                    return true;
                }
                args.iter().any(|a| self.refines(module, a, depth + 1))
            }
            _ => false,
        }
    }

    /// The parts of `v` typed by the type arguments `args`: the items of a
    /// list, the keys and values of a map, and the fields of a record or
    /// variant declared as a bare type parameter.
    fn argument_values(&self, args: &'a [Type], v: &Value<'a>) -> Vec<(&'a Type, Value<'a>)> {
        if args.is_empty() {
            return Vec::new();
        }
        match v {
            Value::List(items) => items.iter().map(|x| (&args[0], x.clone())).collect(),
            Value::Map(entries) if args.len() == 2 => entries
                .iter()
                .flat_map(|(k, x)| [(&args[0], k.clone()), (&args[1], x.clone())])
                .collect(),
            Value::Set(items) => items.iter().map(|x| (&args[0], x.clone())).collect(),
            Value::Data {
                ctor,
                owner,
                fields,
            } => {
                let params = self.env.type_params(&DefId(owner.to_string()));
                let declared: Vec<(String, usize, &'a Type)> =
                    match self.env.items.get(&DefId(ctor.to_string())) {
                        Some(Item::Record { module, decl }) => decl
                            .fields
                            .iter()
                            .map(|f| (f.name.name.clone(), *module, &f.ty))
                            .collect(),
                        Some(Item::Variant {
                            module,
                            decl,
                            index,
                            ..
                        }) => match &decl.variants[*index].payload {
                            VariantPayload::Unit => Vec::new(),
                            VariantPayload::Positional(t) => vec![("0".to_string(), *module, t)],
                            VariantPayload::Fields(fs) => fs
                                .iter()
                                .map(|f| (f.name.name.clone(), *module, &f.ty))
                                .collect(),
                        },
                        _ => Vec::new(),
                    };
                let mut out = Vec::new();
                for (name, module, t) in declared {
                    let declared_ty = self.env.lower(module, t);
                    let arg = params
                        .iter()
                        .position(|p| *p == declared_ty)
                        .and_then(|i| args.get(i));
                    let value = fields.iter().find(|(n, _)| *n == name);
                    if let (Some(arg), Some((_, x))) = (arg, value) {
                        out.push((arg, x.clone()));
                    }
                }
                out
            }
            _ => Vec::new(),
        }
    }

    fn holds(&mut self, f: &mut Frame<'a>, r: &'a Refinement, v: &Value<'a>) -> R<'a, bool> {
        let m = f.module;
        Ok(match &r.kind {
            RefinementKind::Compare { op, value } => {
                let other = self.expr(f, value)?;
                compare(*op, v, &other).map_or_else(|| fail("cannot compare", m, r.span), Ok)?
            }
            RefinementKind::Range { lo, hi } => {
                let (lo, hi) = (self.expr(f, lo)?, self.expr(f, hi)?);
                compare(BinOp::Ge, v, &lo).unwrap_or(false)
                    && compare(BinOp::Lt, v, &hi).unwrap_or(false)
            }
            RefinementKind::Predicate { name, args } => {
                let Some(def) = self.def_at(m, name.span) else {
                    return Ok(true);
                };
                let mut values = vec![(None, v.clone())];
                values.extend(self.eval_args(f, args)?);
                let Some(Item::Fn { module, sig }) = self.env.items.get(&def) else {
                    return Ok(true);
                };
                let first = sig.params.iter().find_map(|p| match p {
                    Param::Named { name, .. } => Some(name.name.as_str()),
                    _ => None,
                });
                values[0].0 = first;
                let callable = Callable {
                    module: *module,
                    sig,
                    body: self.fn_body(&def),
                    owner: String::new(),
                };
                matches!(
                    self.invoke(&callable, None, values, r.span, m)?.0,
                    Value::Bool(true)
                )
            }
            RefinementKind::Not(inner) => !self.holds(f, inner, v)?,
            RefinementKind::All(items) => {
                for i in items {
                    if !self.holds(f, i, v)? {
                        return Ok(false);
                    }
                }
                true
            }
            RefinementKind::Any(items) => {
                for i in items {
                    if self.holds(f, i, v)? {
                        return Ok(true);
                    }
                }
                false
            }
        })
    }

    fn record_decl(&self, v: &Value<'a>) -> Option<(usize, &'a RecordDecl)> {
        let Value::Data { ctor, .. } = v else {
            return None;
        };
        match self.env.items.get(&DefId(ctor.to_string()))? {
            Item::Record { module, decl } => Some((*module, decl)),
            _ => None,
        }
    }

    fn field_refinements(&mut self, v: &Value<'a>, _m: usize, _span: Span) -> R<'a, ()> {
        let Some((module, decl)) = self.record_decl(v) else {
            return Ok(());
        };
        let Value::Data { fields, .. } = v else {
            return Ok(());
        };
        let mut frame = Frame {
            module,
            ..Frame::default()
        };
        for fd in &decl.fields {
            if let Some((_, x)) = fields.iter().find(|(n, _)| *n == fd.name.name) {
                let what = format!("field `{}` of `{}`", fd.name.name, decl.name.name);
                self.refinement_of(&mut frame, &fd.ty, x, &what)?;
            }
        }
        Ok(())
    }

    fn invariants(&mut self, v: &Value<'a>, _m: usize, _span: Span) -> R<'a, ()> {
        let Some((module, decl)) = self.record_decl(v) else {
            return Ok(());
        };
        let mut frame = Frame {
            module,
            self_value: Some(v.clone()),
            ..Frame::default()
        };
        for inv in &decl.invariants {
            if !self.truth(&mut frame, inv)? {
                let text = self.src(module, inv.span);
                return fail(
                    format!(
                        "invariant of `{}` violated: `{text}` is false for {v}",
                        decl.name.name
                    ),
                    module,
                    inv.span,
                );
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ builtins

    /// The standard library's `extern fn`s.
    fn builtin(
        &mut self,
        owner: &str,
        name: &str,
        f: &mut Frame<'a>,
        c: &Callable<'a>,
        span: Span,
        caller: usize,
    ) -> R<'a, Value<'a>> {
        // Updates take the receiver from the frame, so a unique value changes in place.
        let consumes = matches!(
            (owner, name),
            (ty::LIST, "push" | "set" | "remove_last")
                | (ty::SET, "insert")
                | ("std.collections::Map", "insert")
        );
        let taken = if consumes {
            c.sig.params.iter().find_map(|p| match p {
                Param::SelfParam(s) | Param::VarSelf(s) => {
                    f.locals.remove(&format!("local:{}", s.lo))
                }
                _ => None,
            })
        } else {
            None
        };
        let f: &Frame<'a> = f;
        let arg = |i: usize| -> Option<Value<'a>> {
            let p = c.sig.params.iter().filter(|p| !p.is_self()).nth(i)?;
            let Param::Named { name, .. } = p else {
                return None;
            };
            f.locals.get(&format!("local:{}", name.span.lo)).cloned()
        };
        let recv = taken.or_else(|| {
            c.sig.params.iter().find_map(|p| match p {
                Param::SelfParam(s) | Param::VarSelf(s) => {
                    f.locals.get(&format!("local:{}", s.lo)).cloned()
                }
                _ => None,
            })
        });
        let missing = || {
            fail::<Value>(
                format!("`{name}` is not available in the interpreter"),
                caller,
                span,
            )
        };
        let (opt, res) = (ty::OPTION, ty::RESULT);
        use Value::*;
        let v = match (owner, name, recv) {
            (_, "sorted", None) => match arg(0) {
                Some(List(xs)) => Bool(
                    xs.windows(2)
                        .all(|w| compare(BinOp::Le, &w[0], &w[1]).unwrap_or(false)),
                ),
                _ => return missing(),
            },
            (_, "fail", None) => {
                let message = match arg(0) {
                    Some(Str(s)) => s.to_string(),
                    _ => String::new(),
                };
                return fail(message, caller, span);
            }
            (_, "nonempty", None) => match arg(0) {
                Some(List(xs)) => Bool(!xs.is_empty()),
                _ => return missing(),
            },
            (ty::FLOAT, "to_bits", Some(Float(x))) => Int(i128::from(x.to_bits())),
            (ty::FLOAT, "to_bits32", Some(Float(x))) => Int(i128::from((x as f32).to_bits())),
            (ty::FLOAT, "from_bits" | "from_bits32", None) => {
                let n = match arg(0) {
                    Some(Int(n)) => n as u64,
                    _ => 0,
                };
                Float(if name == "from_bits" {
                    f64::from_bits(n)
                } else {
                    f64::from(f32::from_bits(n as u32))
                })
            }
            (ty::FLOAT, "to_int", Some(Float(x))) => {
                if x.is_finite() {
                    let digits = format!("{:.0}", x.trunc());
                    match BigInt::parse(&digits) {
                        Some(n) => wrap(res, "Ok", Some(normal(n))),
                        None => wrap(res, "Err", Some(text(&digits))),
                    }
                } else {
                    let shown = Float(x).to_string();
                    wrap(
                        res,
                        "Err",
                        Some(text(&format!("not a finite number: {shown}"))),
                    )
                }
            }
            (ty::FLOAT, f, Some(Float(x))) if float_fn(f, x, arg(0)).is_some() => {
                Float(float_fn(f, x, arg(0)).unwrap_or(f64::NAN))
            }
            (ty::INT, "to_float", Some(Int(n))) => Float(n as f64),
            (ty::INT, "to_float", Some(Value::Big(n))) => {
                Float(n.to_string().parse().unwrap_or(f64::INFINITY))
            }
            (ty::INT, "to_string", Some(n @ (Int(_) | Value::Big(_)))) => {
                Str(Rc::from(n.to_string().as_str()))
            }
            (ty::STRING, "len", Some(Str(s))) => Int(s.chars().count() as i128),
            (ty::STRING, "to_bytes", Some(Str(s))) => Bytes(Rc::from(s.as_bytes())),
            (ty::STRING, "to_float", Some(Str(s))) => match float_text(s.trim()) {
                Some(x) => wrap(res, "Ok", Some(Float(x))),
                None => wrap(
                    res,
                    "Err",
                    Some(Str(Rc::from(format!("not a number: {s}").as_str()))),
                ),
            },
            (ty::STRING, "codes", Some(Str(s))) => List(Rc::new(
                s.chars().map(|c| Int(i128::from(u32::from(c)))).collect(),
            )),
            (ty::STRING, method, Some(Str(s))) if crate::text::is_native(method) => {
                let text = |v: Option<Value<'a>>| match v {
                    Some(Str(t)) => t.to_string(),
                    _ => String::new(),
                };
                let int = |v: Option<Value<'a>>| match v {
                    Some(Int(n)) => usize::try_from(n).unwrap_or(0),
                    _ => 0,
                };
                let string = |t: String| Str(Rc::from(t.as_str()));
                let strings = |ts: Vec<String>| List(Rc::new(ts.into_iter().map(string).collect()));
                use crate::text;
                match method {
                    "position" => Int(text::position(&s, &text(arg(0)))),
                    "starts_with" => Bool(s.starts_with(text(arg(0)).as_str())),
                    "ends_with" => Bool(s.ends_with(text(arg(0)).as_str())),
                    "slice" => string(text::slice(&s, int(arg(0)), int(arg(1)))),
                    "split" => {
                        strings(s.split(text(arg(0)).as_str()).map(str::to_string).collect())
                    }
                    "lines" => strings(text::lines(&s)),
                    "trim" => string(s.trim_matches(text::white).to_string()),
                    "trim_start" => string(s.trim_start_matches(text::white).to_string()),
                    "trim_end" => string(s.trim_end_matches(text::white).to_string()),
                    "replace" => string(s.replace(text(arg(0)).as_str(), &text(arg(1)))),
                    "to_upper" => string(s.chars().map(text::upper).collect()),
                    "eq_ignore_case" => Bool(
                        s.chars()
                            .map(text::lower)
                            .eq(text(arg(0)).chars().map(text::lower)),
                    ),
                    _ => string(s.chars().map(text::lower).collect()),
                }
            }
            (BITS, op, None) => {
                let word = |v: Option<Value<'a>>| match v {
                    Some(Int(n)) => n as u64,
                    _ => 0,
                };
                Int(i128::from(bits(op, word(arg(0)), word(arg(1)))))
            }
            (ty::STRING, "from_codes", None) => {
                let mut out = String::new();
                let mut ok = true;
                if let Some(List(codes)) = arg(0) {
                    for c in codes.iter() {
                        match c {
                            Int(n) => match u32::try_from(*n).ok().and_then(char::from_u32) {
                                Some(ch) => out.push(ch),
                                None => ok = false,
                            },
                            _ => ok = false,
                        }
                    }
                }
                if ok {
                    wrap(opt, "Some", Some(text(&out)))
                } else {
                    wrap(opt, "None", None)
                }
            }
            (ty::BYTES, "empty", None) => Bytes(Rc::from(&[][..])),
            (ty::BYTES, "of", None) => match arg(0) {
                Some(List(items)) => Bytes(
                    items
                        .iter()
                        .map(|v| match v {
                            Int(n) => *n as u8,
                            _ => 0,
                        })
                        .collect(),
                ),
                _ => return missing(),
            },
            (ty::BYTES, "len", Some(Bytes(b))) => Int(b.len() as i128),
            (ty::BYTES, "at", Some(Bytes(b))) => match arg(0) {
                Some(Int(i)) if i >= 0 && (i as usize) < b.len() => Int(i128::from(b[i as usize])),
                _ => return fail("index out of range", caller, span),
            },
            (ty::LIST, "join", Some(List(items))) => {
                let sep = match arg(0) {
                    Some(Str(s)) => s.to_string(),
                    _ => String::new(),
                };
                let parts: Vec<String> = items
                    .iter()
                    .map(|v| match v {
                        Str(s) => s.to_string(),
                        other => other.to_string(),
                    })
                    .collect();
                Str(Rc::from(parts.join(&sep).as_str()))
            }
            ("std.json::Json", "compact", None) => Str(Rc::from("")),
            ("std.http::Http", "head_parts", None) => {
                let head = match arg(0) {
                    Some(Str(s)) => s.to_string(),
                    _ => String::new(),
                };
                let parts = crate::text::http_head(&head);
                List(Rc::new(
                    parts.iter().map(|p| Str(Rc::from(p.as_str()))).collect(),
                ))
            }
            ("std.tasks::Tasks", "forking", None) => Bool(false),
            ("std.tasks::Tasks", "cores", None) => {
                let real = std::thread::available_parallelism().map_or(1, |n| n.get() as i128);
                Int(if self.host == Host::Real { real } else { 1 })
            }
            ("std.tasks::Tasks", "fork" | "deliver" | "collect" | "status", None) => {
                return fail("tasks run in place in the interpreter", caller, span);
            }
            ("std.json::Json", "quoted", None) => {
                let s = match arg(0) {
                    Some(Str(s)) => s.to_string(),
                    _ => String::new(),
                };
                Str(Rc::from(crate::text::json_quote(&s).as_str()))
            }
            (ty::BYTES, "position", Some(Bytes(b))) => {
                let part = match arg(0) {
                    Some(Bytes(p)) => p.to_vec(),
                    _ => Vec::new(),
                };
                let at = if part.is_empty() {
                    Some(0)
                } else {
                    b.windows(part.len()).position(|w| w == part.as_slice())
                };
                Int(at.map_or(-1, |i| i as i128))
            }
            (ty::BYTES, "slice", Some(Bytes(b))) => match (arg(0), arg(1)) {
                (Some(Int(lo)), Some(Int(hi)))
                    if 0 <= lo && lo <= hi && (hi as usize) <= b.len() =>
                {
                    Bytes(Rc::from(&b[lo as usize..hi as usize]))
                }
                _ => return fail("slice out of range", caller, span),
            },
            (ty::BYTES, "concat", Some(Bytes(b))) => match arg(0) {
                Some(Bytes(c)) => Bytes(b.iter().chain(c.iter()).copied().collect()),
                _ => return missing(),
            },
            (ty::BYTES, "to_list", Some(Bytes(b))) => {
                List(Rc::new(b.iter().map(|x| Int(i128::from(*x))).collect()))
            }
            (ty::BYTES, "to_text", Some(Bytes(b))) => match std::str::from_utf8(&b) {
                Ok(t) => wrap(res, "Ok", Some(text(t))),
                Err(e) => {
                    let at = Int(e.valid_up_to() as i128);
                    let not = data(
                        "std.prelude::Bytes::NotUtf8",
                        "std.prelude::Bytes::NotUtf8",
                        vec![("at".to_string(), at)],
                    );
                    wrap(res, "Err", Some(not))
                }
            },
            (ty::STRING, "chars", Some(Str(s))) => List(Rc::new(
                s.chars()
                    .map(|c| text(c.encode_utf8(&mut [0; 4])))
                    .collect(),
            )),
            (ty::STRING, "to_int", Some(Str(s))) => match BigInt::parse(s.trim()) {
                Some(n) => wrap(res, "Ok", Some(normal(n))),
                None => wrap(
                    res,
                    "Err",
                    Some(Str(Rc::from(format!("not an integer: {s}").as_str()))),
                ),
            },
            (ty::LIST, "empty" | "with_capacity", None) => List(Rc::new(Vec::new())),
            (ty::LIST, "len", Some(List(xs))) => Int(xs.len() as i128),
            (ty::LIST, "at", Some(List(xs))) => match arg(0) {
                Some(Int(i)) if i >= 0 && (i as usize) < xs.len() => xs[i as usize].clone(),
                _ => return fail("index out of range", caller, span),
            },
            (ty::LIST, "set", Some(List(mut xs))) => match arg(0) {
                Some(Int(i)) if i >= 0 && (i as usize) < xs.len() => {
                    Rc::make_mut(&mut xs)[i as usize] = arg(1).unwrap_or_else(unit);
                    List(xs)
                }
                _ => return fail("index out of range", caller, span),
            },
            (ty::LIST, "remove_last", Some(List(mut xs))) => {
                Rc::make_mut(&mut xs).pop();
                List(xs)
            }
            (ty::LIST, "last", Some(List(xs))) => match xs.last() {
                Some(x) => wrap(opt, "Some", Some(x.clone())),
                None => wrap(opt, "None", None),
            },
            (ty::LIST, "first", Some(List(xs))) => match xs.first() {
                Some(x) => wrap(opt, "Some", Some(x.clone())),
                None => wrap(opt, "None", None),
            },
            (ty::LIST, "push", Some(List(mut xs))) => {
                Rc::make_mut(&mut xs).push(arg(0).unwrap_or_else(unit));
                List(xs)
            }
            (ty::LIST, "map", Some(List(xs))) => {
                let g = arg(0).unwrap_or_else(unit);
                let mut out = Vec::with_capacity(xs.len());
                for x in xs.iter() {
                    out.push(self.apply(g.clone(), vec![x.clone()], span, caller)?);
                }
                List(Rc::new(out))
            }
            (ty::LIST, "fold", Some(List(xs))) => {
                let (mut acc, g) = (arg(0).unwrap_or_else(unit), arg(1).unwrap_or_else(unit));
                for x in xs.iter() {
                    acc = self.apply(g.clone(), vec![acc, x.clone()], span, caller)?;
                }
                acc
            }
            (ty::OPTION, "is_some", Some(v)) => Bool(ctor_name(&v) == Some("Some")),
            (ty::OPTION, "is_none", Some(v)) => Bool(ctor_name(&v) == Some("None")),
            (ty::RESULT, "is_ok", Some(v)) => Bool(ctor_name(&v) == Some("Ok")),
            (ty::RESULT, "is_err", Some(v)) => Bool(ctor_name(&v) == Some("Err")),
            (ty::OPTION | ty::RESULT, "unwrap", Some(v)) => match payload(&v) {
                Some(x) if matches!(ctor_name(&v), Some("Some" | "Ok")) => x,
                _ => return fail(format!("`unwrap` on {v}"), caller, span),
            },
            ("std.collections::Map", "empty", None) => Map(Rc::new(Vec::new())),
            (_, "hash", Some(v)) => Int(self.hash(&v)),
            (_, "to_data", Some(v)) => self.encode_value(&v),
            (ty::DATA, "decode" | "decode_text", Some(d)) => {
                let id = self
                    .env
                    .generic_ids(c.module, &c.sig.generics)
                    .pop()
                    .unwrap_or_default();
                let target = self.substs.last().and_then(|s| s.get(&id)).cloned();
                match target {
                    Some(t) if t.is_known() => {
                        let outer = self.text_scalars;
                        self.text_scalars = name == "decode_text";
                        let decoded = self.decode_value(&d, &t, "");
                        self.text_scalars = outer;
                        match decoded {
                            Ok(v) => wrap(res, "Ok", Some(v)),
                            Err(e) => wrap(res, "Err", Some(e)),
                        }
                    }
                    _ => {
                        return fail(
                            "`decode` needs to know the type it decodes into",
                            caller,
                            span,
                        );
                    }
                }
            }
            (ty::INT, "zero", Some(_)) => Int(0),
            (_, "num_zero", None) => {
                let id = self
                    .env
                    .generic_ids(c.module, &c.sig.generics)
                    .pop()
                    .unwrap_or_default();
                match self.substs.last().and_then(|s| s.get(&id)) {
                    Some(t) if t.is(ty::FLOAT) => Float(0.0),
                    Some(t) if t.is(ty::INT) => Int(0),
                    _ => return fail("`num_zero` needs to know its number type", caller, span),
                }
            }
            (ty::FLOAT, "zero", Some(_)) => Float(0.0),
            (ty::MAP, "remove", Some(Map(entries))) => {
                let key = arg(0).unwrap_or_else(unit);
                Map(Rc::new(
                    entries.iter().filter(|(k, _)| *k != key).cloned().collect(),
                ))
            }
            (ty::MAP, "contains", Some(Map(entries))) => {
                let key = arg(0).unwrap_or_else(unit);
                Bool(entries.iter().any(|(k, _)| *k == key))
            }
            (ty::MAP, "len", Some(Map(entries))) => Int(entries.len() as i128),
            (ty::MAP, "keys", Some(Map(entries))) => {
                List(Rc::new(entries.iter().map(|(k, _)| k.clone()).collect()))
            }
            (ty::MAP, "values", Some(Map(entries))) => {
                List(Rc::new(entries.iter().map(|(_, v)| v.clone()).collect()))
            }
            (ty::SET, "empty", None) => Set(Rc::new(Vec::new())),
            (ty::SET, "of", None) => {
                let mut out: Vec<Value> = Vec::new();
                if let Some(List(items)) = arg(0) {
                    for x in items.iter() {
                        if !out.contains(x) {
                            out.push(x.clone());
                        }
                    }
                }
                Set(Rc::new(out))
            }
            (ty::SET, "contains", Some(Set(items))) => {
                Bool(items.contains(&arg(0).unwrap_or_else(unit)))
            }
            (ty::SET, "insert", Some(Set(items))) => {
                let x = arg(0).unwrap_or_else(unit);
                let mut items = items;
                if !items.contains(&x) {
                    Rc::make_mut(&mut items).push(x);
                }
                Set(items)
            }
            (ty::SET, "remove", Some(Set(items))) => {
                let x = arg(0).unwrap_or_else(unit);
                Set(Rc::new(
                    items.iter().filter(|y| **y != x).cloned().collect(),
                ))
            }
            (ty::SET, "len", Some(Set(items))) => Int(items.len() as i128),
            (ty::SET, "items", Some(Set(items))) => List(Rc::new((*items).clone())),
            (
                ty::SET,
                op @ ("union" | "intersection" | "difference" | "is_subset"),
                Some(Set(a)),
            ) => {
                let b = match arg(0) {
                    Some(Set(b)) => b,
                    _ => Rc::new(Vec::new()),
                };
                match op {
                    "union" => {
                        let mut out = (*a).clone();
                        out.extend(b.iter().filter(|x| !a.contains(x)).cloned());
                        Set(Rc::new(out))
                    }
                    "intersection" => Set(Rc::new(
                        a.iter().filter(|x| b.contains(x)).cloned().collect(),
                    )),
                    "difference" => Set(Rc::new(
                        a.iter().filter(|x| !b.contains(x)).cloned().collect(),
                    )),
                    _ => Bool(a.iter().all(|x| b.contains(x))),
                }
            }
            (_, "compare", Some(a)) => {
                let b = arg(0).unwrap_or_else(unit);
                let variant = match self.order(&a, &b) {
                    std::cmp::Ordering::Less => "Less",
                    std::cmp::Ordering::Equal => "Equal",
                    std::cmp::Ordering::Greater => "Greater",
                };
                wrap(ty::ORDERING, variant, None)
            }
            // Deterministic fakes (D069): a clock that starts at a fixed instant
            // and advances 1 ms per reading, and a seeded random generator.
            (CLOCK, "now", Some(Cap(..))) if self.host == Host::Real => {
                let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
                Int(since.map_or(0, |d| d.as_millis() as i128))
            }
            (CLOCK, "now", Some(Cap(..))) => {
                self.clock += 1;
                Int(self.clock)
            }
            (CLOCK, "sleep", Some(Cap(..))) => {
                let ms = match arg(0) {
                    Some(Int(n)) => n.max(0),
                    _ => 0,
                };
                if self.host == Host::Real {
                    let ms = u64::try_from(ms).unwrap_or(u64::MAX);
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                } else {
                    self.clock = self.clock.saturating_add(ms);
                }
                unit()
            }
            (CONSOLE, _, Some(Cap(..))) => return self.console(name, &arg, caller, span),
            (LOG, "emit", Some(Cap(..))) => {
                let (Some(Int(level)), Some(Str(text)), Some(Str(json))) = (arg(0), arg(1), arg(2))
                else {
                    return fail("`emit` needs a level and two lines", caller, span);
                };
                if self.host == Host::Real {
                    let (shown, as_json) = log_setting();
                    if level >= shown {
                        eprintln!("{}", if as_json { &*json } else { &*text });
                    }
                } else {
                    self.log.push(json.to_string());
                }
                unit()
            }
            (LOG, "entries", Some(Cap(..))) => {
                List(Rc::new(self.log.iter().map(|l| text(l)).collect()))
            }
            (ENV, _, Some(Cap(_, scope))) => {
                return self.environment(name, &scope, &arg, caller, span);
            }
            (RANDOM, "int", Some(Cap(..))) => match (arg(0), arg(1)) {
                (Some(Int(lo)), Some(Int(hi))) if lo < hi && hi.checked_sub(lo).is_some() => {
                    let mut draw = || {
                        self.random.0 ^= self.random.0 << 13;
                        self.random.0 ^= self.random.0 >> 7;
                        self.random.0 ^= self.random.0 << 17;
                        self.random.0
                    };
                    let range = (hi - lo) as u128;
                    // Ranges past 64 bits take two draws, as the compiled runtime does.
                    let n = match u64::try_from(range) {
                        Ok(r) => u128::from(draw() % r),
                        Err(_) => ((u128::from(draw()) << 64) | u128::from(draw())) % range,
                    };
                    Int(lo + n as i128)
                }
                _ => return fail("`int` needs `low < high`, within 128 bits", caller, span),
            },
            (FS | FS_READ, _, Some(Cap(kind, scope))) => {
                return self.fs(name, (&kind, &scope), &arg, caller, span);
            }
            (PROCESS, "stub", Some(Cap(..))) => {
                if let (Some(Str(program)), Some(output)) = (arg(0), arg(1)) {
                    self.programs.retain(|(p, _)| **p != *program);
                    self.programs.push((program.to_string(), output));
                }
                unit()
            }
            (PROCESS, "only", Some(Cap(_, scope))) => {
                let allowed = |p: &str| match scope.strip_prefix(ENV_ONLY) {
                    Some(names) => names.split('\n').any(|n| n == p),
                    None => true,
                };
                let names: Vec<String> = match arg(0) {
                    Some(List(items)) => items
                        .iter()
                        .map(|i| i.to_string())
                        .filter(|n| allowed(n))
                        .collect(),
                    _ => Vec::new(),
                };
                Cap(
                    Rc::from(PROCESS),
                    Rc::from(format!("{ENV_ONLY}{}", names.join("\n")).as_str()),
                )
            }
            (PROCESS, "spawn", Some(Cap(_, scope))) => {
                let program = match arg(0) {
                    Some(Str(p)) => p.to_string(),
                    _ => String::new(),
                };
                let allowed = match scope.strip_prefix(ENV_ONLY) {
                    Some(names) => names.split('\n').any(|n| n == program),
                    None => true,
                };
                let strings = |v: Option<Value<'a>>| -> Vec<String> {
                    match v {
                        Some(List(items)) => items.iter().map(|i| i.to_string()).collect(),
                        _ => Vec::new(),
                    }
                };
                let raw =
                    |kind: i128, status: i128, out: &[u8], err: &[u8], message: &str| Value::Data {
                        ctor: Rc::from("std.process::Raw"),
                        owner: Rc::from("std.process::Raw"),
                        fields: Rc::new(vec![
                            ("kind".to_string(), Int(kind)),
                            ("status".to_string(), Int(status)),
                            ("stdout".to_string(), Value::Bytes(Rc::from(out))),
                            ("stderr".to_string(), Value::Bytes(Rc::from(err))),
                            ("message".to_string(), text(message)),
                        ]),
                    };
                if !allowed {
                    raw(4, 0, &[], &[], "")
                } else if self.host == Host::Real {
                    let stdin = match arg(4) {
                        Some(Value::Bytes(b)) => b.to_vec(),
                        _ => Vec::new(),
                    };
                    let dir = match arg(3) {
                        Some(Str(d)) => d.to_string(),
                        _ => String::new(),
                    };
                    let ms = match arg(5) {
                        Some(Int(n)) => n.max(1) as u64,
                        _ => 60_000,
                    };
                    let (kind, status, out, err, message) = run_program(
                        &program,
                        &strings(arg(1)),
                        &strings(arg(2)),
                        &dir,
                        &stdin,
                        ms,
                    );
                    raw(kind, status, &out, &err, &message)
                } else {
                    match self.programs.iter().find(|(p, _)| *p == program) {
                        Some((_, Value::Data { fields, .. })) => {
                            let field = |n: &str| {
                                fields.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone())
                            };
                            let bytes = |v: Option<Value<'a>>| match v {
                                Some(Value::Bytes(b)) => b.to_vec(),
                                _ => Vec::new(),
                            };
                            let status = match field("status") {
                                Some(Int(n)) => n,
                                _ => 0,
                            };
                            raw(
                                0,
                                status,
                                &bytes(field("stdout")),
                                &bytes(field("stderr")),
                                "",
                            )
                        }
                        _ => raw(1, 0, &[], &[], ""),
                    }
                }
            }
            (LISTEN, _, Some(Cap(..))) => {
                let real = self.host == Host::Real;
                return Ok(self.listen.call(name, &arg, real));
            }
            (
                NET,
                "lookup" | "open" | "transmit" | "take" | "shut" | "script_peer" | "sent_on"
                | "stub_lookup",
                Some(Cap(..)),
            ) => {
                let real = self.host == Host::Real;
                socket_call(&mut self.sockets, name, &arg, real)
            }
            (NET, "stub", Some(Cap(..))) => return self.net(name, &arg),
            (NET, "get" | "post", Some(Cap(..))) if self.host == Host::Real => real_net(name, &arg),
            (NET, _, Some(Cap(..))) => return self.net(name, &arg),
            (SQL, "connect", Some(Cap(..))) => {
                let path = match arg(0) {
                    Some(Str(p)) => p.to_string(),
                    _ => String::new(),
                };
                if self.databases.contains_key(&path) {
                    return Ok(text(""));
                }
                let opened = if self.host == Host::Real {
                    rusqlite::Connection::open(&path)
                } else {
                    rusqlite::Connection::open_in_memory()
                };
                match opened {
                    Ok(conn) => {
                        let _ = conn.busy_timeout(std::time::Duration::from_millis(5000));
                        self.databases.insert(path, conn);
                        text("")
                    }
                    Err(e) => text(&format!("cannot open {path}: {e}")),
                }
            }
            (SQL, "handle", Some(Cap(..))) => match arg(0) {
                Some(Str(p)) => Cap(Rc::from(SQL_DB), p),
                _ => Cap(Rc::from(SQL_DB), Rc::from("")),
            },
            (SQL_DB, "read_only", Some(Cap(_, path))) => Cap(Rc::from(SQL_READ), path),
            (SQL_DB | SQL_READ, "run", Some(Cap(kind, path))) => {
                let read_only = *kind == *SQL_READ;
                let sql = match arg(0) {
                    Some(Str(t)) => t.to_string(),
                    _ => String::new(),
                };
                let mode = match arg(2) {
                    Some(Int(n)) if !read_only => n,
                    _ => 1,
                };
                let params = arg(1).map(|c| sql_params(&c)).unwrap_or_default();
                let raw = match self.databases.get(&*path) {
                    Some(conn) => sql_run(conn, &sql, &params, mode, read_only),
                    None => SqlRaw::failed(21, "the database is not open"),
                };
                raw.value()
            }
            (DB_WRITE, "read_only", Some(Cap(..))) => Cap(Rc::from(DB_READ), Rc::from("")),
            (DB_READ | DB_WRITE, "load" | "all" | "store" | "erase", Some(Cap(..))) => {
                let text_arg = |i: usize| match arg(i) {
                    Some(Str(t)) => t.to_string(),
                    _ => String::new(),
                };
                let real = self.host == Host::Real;
                let (table, key) = (text_arg(0), text_arg(1));
                let record = |ctor: &str, fields: Vec<(&str, Value<'a>)>| Value::Data {
                    ctor: Rc::from(ctor),
                    owner: Rc::from(ctor),
                    fields: Rc::new(
                        fields
                            .into_iter()
                            .map(|(n, v)| (n.to_string(), v))
                            .collect(),
                    ),
                };
                match name {
                    "load" => match self.tables.open(&table, real) {
                        Err(e) => record(
                            "std.db::Found",
                            vec![("status", Int(2)), ("value", text(&e))],
                        ),
                        Ok(t) => match t.get(&key) {
                            Some(v) => record(
                                "std.db::Found",
                                vec![("status", Int(0)), ("value", text(v))],
                            ),
                            None => record(
                                "std.db::Found",
                                vec![("status", Int(1)), ("value", text(""))],
                            ),
                        },
                    },
                    "all" => match self.tables.open(&table, real) {
                        Err(e) => record(
                            "std.db::Rows",
                            vec![("error", text(&e)), ("values", List(Rc::new(Vec::new())))],
                        ),
                        Ok(t) => {
                            let values = t.values().map(|v| text(v)).collect();
                            record(
                                "std.db::Rows",
                                vec![("error", text("")), ("values", List(Rc::new(values)))],
                            )
                        }
                    },
                    _ => {
                        let value = (name == "store").then(|| text_arg(2));
                        match self.tables.change(&table, &key, value.as_deref(), real) {
                            Ok(()) => text(""),
                            Err(e) => text(&e),
                        }
                    }
                }
            }
            ("std.collections::Map", "get", Some(Map(entries))) => {
                let key = arg(0).unwrap_or_else(unit);
                match entries.iter().find(|(k, _)| *k == key) {
                    Some((_, v)) => wrap(opt, "Some", Some(v.clone())),
                    None => wrap(opt, "None", None),
                }
            }
            ("std.collections::Map", "insert", Some(Map(mut entries))) => {
                let (key, value) = (arg(0).unwrap_or_else(unit), arg(1).unwrap_or_else(unit));
                let out = Rc::make_mut(&mut entries);
                out.retain(|(k, _)| *k != key);
                out.push((key, value));
                Map(entries)
            }
            _ => return missing(),
        };
        Ok(v)
    }
}

// ------------------------------------------------------------ SQLite

/// What a statement did, as `std.sql::Raw` reports it.
#[derive(Default)]
struct SqlRaw {
    code: i64,
    message: String,
    changes: i64,
    last_id: i64,
    columns: Vec<String>,
    cells: Vec<rusqlite::types::Value>,
}

impl SqlRaw {
    fn failed(code: i64, message: &str) -> SqlRaw {
        SqlRaw {
            code,
            message: message.to_string(),
            ..SqlRaw::default()
        }
    }

    fn error(e: rusqlite::Error) -> SqlRaw {
        use rusqlite::Error as E;
        match e {
            E::SqliteFailure(f, m) => {
                SqlRaw::failed(i64::from(f.extended_code), &m.unwrap_or(f.to_string()))
            }
            E::SqlInputError { error, msg, .. } => {
                SqlRaw::failed(i64::from(error.extended_code), &msg)
            }
            E::MultipleStatement => SqlRaw::failed(1, SQL_SEVERAL),
            E::Empty => SqlRaw::failed(1, SQL_EMPTY),
            other => SqlRaw::failed(1, &other.to_string()),
        }
    }

    fn value<'a>(self) -> Value<'a> {
        use rusqlite::types::Value as V;
        let cell = |c: V| match c {
            V::Null => wrap(ty::DATA, "Null", None),
            V::Integer(n) => wrap(ty::DATA, "Int", Some(Value::Int(i128::from(n)))),
            V::Real(x) => wrap(ty::DATA, "Float", Some(Value::Float(x))),
            V::Text(t) => wrap(ty::DATA, "Text", Some(text(&t))),
            V::Blob(b) => wrap(ty::DATA, "Bytes", Some(Value::Bytes(Rc::from(b)))),
        };
        let width = self.columns.len().max(1);
        let mut rows = Vec::new();
        let mut cells = self.cells.into_iter();
        while cells.len() > 0 {
            let entries: Vec<Value<'a>> = self
                .columns
                .iter()
                .zip(cells.by_ref().take(width))
                .map(|(name, c)| entry(name, cell(c)))
                .collect();
            rows.push(wrap(ty::DATA, "Table", Some(Value::List(Rc::new(entries)))));
        }
        let list = |items: Vec<Value<'a>>| Value::List(Rc::new(items));
        let fields = vec![
            ("code", Value::Int(i128::from(self.code))),
            ("message", text(&self.message)),
            ("changes", Value::Int(i128::from(self.changes))),
            ("last_id", Value::Int(i128::from(self.last_id))),
            ("columns", list(Vec::new())),
            ("kinds", list(Vec::new())),
            ("ints", list(Vec::new())),
            ("floats", list(Vec::new())),
            ("texts", list(Vec::new())),
            ("blobs", list(Vec::new())),
            ("rows", list(rows)),
        ];
        let fields = fields
            .into_iter()
            .map(|(n, v)| (n.to_string(), v))
            .collect();
        data("std.sql::Raw", "std.sql::Raw", fields)
    }
}

const SQL_SEVERAL: &str =
    "the SQL text holds several statements: execute and query run one, script runs several";
const SQL_EMPTY: &str = "the SQL text holds no statement";
const SQL_WRITES: &str = "a read-only database cannot run a statement that writes";

/// The values of a `std.sql::Cells` record, in order.
fn sql_params(cells: &Value) -> Vec<rusqlite::types::Value> {
    use rusqlite::types::Value as V;
    let Value::Data { fields, .. } = cells else {
        return Vec::new();
    };
    let items = |name: &str| match fields.iter().find(|(n, _)| n == name) {
        Some((_, Value::List(items))) => items.clone(),
        _ => Rc::new(Vec::new()),
    };
    let (kinds, ints, floats, texts, blobs) = (
        items("kinds"),
        items("ints"),
        items("floats"),
        items("texts"),
        items("blobs"),
    );
    let (mut i, mut f, mut t, mut b) = (ints.iter(), floats.iter(), texts.iter(), blobs.iter());
    kinds
        .iter()
        .map(|k| match k {
            Value::Int(1) => match i.next() {
                Some(Value::Int(n)) => V::Integer(*n as i64),
                _ => V::Null,
            },
            Value::Int(2) => match f.next() {
                Some(Value::Float(x)) => V::Real(*x),
                _ => V::Null,
            },
            Value::Int(3) => match t.next() {
                Some(Value::Str(s)) => V::Text(s.to_string()),
                _ => V::Null,
            },
            Value::Int(4) => match b.next() {
                Some(Value::Bytes(x)) => V::Blob(x.to_vec()),
                _ => V::Null,
            },
            _ => V::Null,
        })
        .collect()
}

/// Runs `sql` on `conn`: mode 0 one statement, 1 one statement keeping its
/// rows, 2 a script. Text that is not UTF-8 comes back as bytes.
fn sql_run(
    conn: &rusqlite::Connection,
    sql: &str,
    params: &[rusqlite::types::Value],
    mode: i128,
    read_only: bool,
) -> SqlRaw {
    use rusqlite::types::{Value as V, ValueRef};
    if mode == 2 {
        return match conn.execute_batch(sql) {
            Ok(()) => SqlRaw {
                changes: conn.changes() as i64,
                last_id: conn.last_insert_rowid(),
                ..SqlRaw::default()
            },
            Err(e) => SqlRaw::error(e),
        };
    }
    let mut stmt = match conn.prepare(sql) {
        Ok(s) => s,
        Err(e) => return SqlRaw::error(e),
    };
    let writes = !stmt.readonly();
    if read_only && writes {
        return SqlRaw::failed(8, SQL_WRITES);
    }
    if stmt.parameter_count() != params.len() {
        let message = format!(
            "the statement takes {} parameters, {} given",
            stmt.parameter_count(),
            params.len()
        );
        return SqlRaw::failed(25, &message);
    }
    for (i, p) in params.iter().enumerate() {
        if let Err(e) = stmt.raw_bind_parameter(i + 1, p) {
            return SqlRaw::error(e);
        }
    }
    let columns: Vec<String> = stmt.column_names().map(str::to_string).collect();
    let width = columns.len();
    let mut cells = Vec::new();
    let mut rows = stmt.raw_query();
    loop {
        match rows.next() {
            Ok(Some(row)) if mode == 1 => {
                for k in 0..width {
                    cells.push(match row.get_ref(k) {
                        Ok(ValueRef::Integer(n)) => V::Integer(n),
                        Ok(ValueRef::Real(x)) => V::Real(x),
                        Ok(ValueRef::Text(t)) => match std::str::from_utf8(t) {
                            Ok(s) => V::Text(s.to_string()),
                            Err(_) => V::Blob(t.to_vec()),
                        },
                        Ok(ValueRef::Blob(b)) => V::Blob(b.to_vec()),
                        _ => V::Null,
                    });
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(e) => return SqlRaw::error(e),
        }
    }
    drop(rows);
    SqlRaw {
        changes: if writes { conn.changes() as i64 } else { 0 },
        last_id: conn.last_insert_rowid(),
        columns: if mode == 1 { columns } else { Vec::new() },
        cells,
        ..SqlRaw::default()
    }
}

// ------------------------------------------------------------ capability fakes

/// `path` inside the directory `scope` of the fake file system, or `None`
/// when it leaves it (`..` above the scope).
fn fake_path(scope: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = scope.split('/').filter(|p| !p.is_empty()).collect();
    let floor = parts.len();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.len() > floor => {
                parts.pop();
            }
            ".." => return None,
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// How `writ run` ended.
pub(crate) enum Ending {
    /// `main` returned `Unit`, `Ok` or `Env.Exit`: the exit status.
    Status(i32),
    /// `main` returned `Err`: the error, printed.
    Error(String),
    /// A contract or runtime check failed.
    Failed {
        message: String,
        module: usize,
        span: Span,
    },
}

const ENV_EXIT: &str = "std.env::Env::Exit";

/// Marks an `Env` narrowed by `only`; the visible names follow, one per line.
const ENV_ONLY: &str = "only\n";

/// A seed for `Random` under `writ run`: the OS's randomness where there is
/// some, else the time and process id.
fn entropy() -> u64 {
    use std::io::Read;
    let mut bytes = [0u8; 8];
    let from_os = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    let seed = match from_os {
        Ok(()) => u64::from_le_bytes(bytes),
        Err(_) => {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            now.map_or(0, |d| d.as_nanos() as u64) ^ u64::from(std::process::id()).rotate_left(32)
        }
    };
    seed | 1
}

/// The file system under `writ run`: paths are relative to the working
/// directory, already confined to the capability's scope by `fake_path`.
fn real_fs<'a>(
    name: &str,
    path: &str,
    given: &str,
    arg: &dyn Fn(usize) -> Option<Value<'a>>,
    caller: usize,
    span: Span,
) -> R<'a, Value<'a>> {
    use std::io::ErrorKind;
    let at = std::path::Path::new(if path.is_empty() { "." } else { path });
    let failure = |e: std::io::Error| {
        let variant = match e.kind() {
            ErrorKind::NotFound => "NotFound",
            ErrorKind::PermissionDenied => "PermissionDenied",
            ErrorKind::InvalidData => "NotText",
            _ => "Io",
        };
        let field = if variant == "Io" {
            ("message", text(&e.to_string()))
        } else {
            ("path", text(given))
        };
        err(error(FS_ERROR, variant, &[field]))
    };
    Ok(match name {
        "read" => std::fs::read_to_string(at).map_or_else(failure, |t| ok(text(&t))),
        "read_bytes" => {
            std::fs::read(at).map_or_else(failure, |b| ok(Value::Bytes(Rc::from(b.as_slice()))))
        }
        "write" => {
            let Some(Value::Str(t)) = arg(1) else {
                return fail("`write` needs text", caller, span);
            };
            let parent = at.parent().filter(|p| !p.as_os_str().is_empty());
            let written = parent
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(at, t.as_bytes()));
            written.map_or_else(failure, |()| ok(unit()))
        }
        "remove" => std::fs::remove_file(at).map_or_else(failure, |()| ok(unit())),
        "list" => match std::fs::read_dir(at) {
            Ok(entries) => {
                let mut names: Vec<String> = entries
                    .filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                ok(Value::List(Rc::new(
                    names.iter().map(|n| text(n)).collect(),
                )))
            }
            Err(e) => failure(e),
        },
        _ => {
            return fail(
                format!("`{name}` is not available in `writ run`"),
                caller,
                span,
            );
        }
    })
}

/// A socket primitive of `std.net` (`crate::sockets`): a `std.net::Raw`,
/// or Unit for those that only act.
fn socket_call<'a>(
    sockets: &mut crate::sockets::Sockets,
    name: &str,
    arg: &dyn Fn(usize) -> Option<Value<'a>>,
    real: bool,
) -> Value<'a> {
    let int = |i: usize| match arg(i) {
        Some(Value::Int(n)) => n,
        Some(Value::Big(_)) => i128::MAX,
        _ => 0,
    };
    let string = |i: usize| match arg(i) {
        Some(Value::Str(s)) => s.to_string(),
        _ => String::new(),
    };
    let bytes = |i: usize| match arg(i) {
        Some(Value::Bytes(b)) => b.to_vec(),
        _ => Vec::new(),
    };
    let raw = match name {
        "lookup" => sockets.lookup(&string(0), real),
        "open" => sockets.open(&string(0), int(1), int(2), real),
        "transmit" => sockets.transmit(int(0), &bytes(1), int(2)),
        "take" => sockets.take(int(0), int(1), int(2)),
        "sent_on" => sockets.sent(int(0)),
        "shut" => {
            sockets.shut(int(0));
            return unit();
        }
        "script_peer" => {
            sockets.script(&string(0), int(1), &bytes(2));
            return unit();
        }
        _ => {
            sockets.stub_lookup(&string(0), &bytes(1));
            return unit();
        }
    };
    data(
        "std.net::Raw",
        "std.net::Raw",
        vec![
            ("code".to_string(), Value::Int(raw.code)),
            ("id".to_string(), Value::Int(raw.id)),
            ("bytes".to_string(), Value::Bytes(Rc::from(raw.bytes))),
            (
                "message".to_string(),
                Value::Str(Rc::from(raw.message.as_str())),
            ),
        ],
    )
}

/// `Net.get` and `Net.post` under `writ run`, over HTTP (`crate::net`).
fn real_net<'a>(name: &str, arg: &dyn Fn(usize) -> Option<Value<'a>>) -> Value<'a> {
    let string = |i: usize| match arg(i) {
        Some(Value::Str(s)) => s.to_string(),
        _ => String::new(),
    };
    let url = string(0);
    let (body, timeout_at) = if name == "post" {
        (Some(string(1)), 2)
    } else {
        (None, 1)
    };
    let ms = match arg(timeout_at) {
        Some(Value::Int(n)) => u64::try_from(n).unwrap_or(u64::MAX),
        _ => u64::MAX,
    };
    let method = if name == "post" { "POST" } else { "GET" };
    let timeout = std::time::Duration::from_millis(ms);
    match crate::net::request(method, &url, body.as_deref(), timeout) {
        Ok(r) => ok(data(
            "std.net::Net::Response",
            "std.net::Net::Response",
            vec![
                ("status".to_string(), Value::Int(i128::from(r.status))),
                ("body".to_string(), Value::Bytes(Rc::from(r.body))),
            ],
        )),
        Err(crate::net::NetError::Timeout) => err(error(NET_ERROR, "Timeout", &[])),
        Err(crate::net::NetError::InvalidUrl) => {
            err(error(NET_ERROR, "InvalidUrl", &[("url", text(&url))]))
        }
        Err(crate::net::NetError::Unreachable(m)) => {
            err(error(NET_ERROR, "Unreachable", &[("message", text(&m))]))
        }
    }
}

/// A decimal number as `String.to_float` reads it: digits with an optional
/// sign, point and exponent (no `inf`, `NaN` or hexadecimal), correctly rounded.
pub(crate) fn float_text(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = usize::from(b.first() == Some(&b'-') || b.first() == Some(&b'+'));
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start
    };
    let whole = digits(&mut i);
    let mut frac = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        frac = digits(&mut i);
    }
    if whole + frac == 0 {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'-' | b'+')) {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    s.parse().ok()
}

/// A `Data.Entry`.
fn entry<'a>(key: &str, value: Value<'a>) -> Value<'a> {
    let id = "std.data::Data::Entry";
    data(
        id,
        id,
        vec![("key".to_string(), text(key)), ("value".to_string(), value)],
    )
}

/// A `Data.Entry`'s key and value.
fn entry_parts<'a>(e: &Value<'a>) -> (String, Value<'a>) {
    match e {
        Value::Data { fields, .. } => {
            let get = |n: &str| fields.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
            let key = match get("key") {
                Some(Value::Str(s)) => s.to_string(),
                _ => String::new(),
            };
            (key, get("value").unwrap_or_else(unit))
        }
        _ => (String::new(), unit()),
    }
}

fn data_error<'a>(path: &str, expected: &str, found: &str) -> Value<'a> {
    let id = "std.data::Data::Error";
    data(
        id,
        id,
        vec![
            ("path".to_string(), text(path)),
            ("expected".to_string(), text(expected)),
            ("found".to_string(), text(found)),
        ],
    )
}

/// `path.key`, or `key` at the root.
fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

/// A field's name in documents: its `@data(name: ...)`, or its own.
pub(crate) fn document_name(f: &FieldDecl) -> String {
    f.attributes
        .iter()
        .filter(|a| a.name.name == "data")
        .flat_map(|a| &a.args)
        .find_map(|arg| match &arg.value {
            Lit::Str(s) if arg.label.name == "name" => Some(s.clone()),
            _ => None,
        })
        .unwrap_or_else(|| f.name.name.clone())
}

/// A document, briefly, for `Data.Error.found`.
fn describe(d: &Value) -> String {
    let Value::Data { ctor, fields, .. } = d else {
        return d.to_string();
    };
    let payload = fields.first().map(|(_, x)| x);
    match (ctor.rsplit("::").next().unwrap_or(""), payload) {
        ("Null", _) => "null".to_string(),
        ("Text", Some(Value::Str(s))) => format!("\"{s}\""),
        ("Bytes", _) => "bytes".to_string(),
        ("List", _) => "a list".to_string(),
        ("Table", _) => "an object".to_string(),
        ("Time", _) => "a time".to_string(),
        (_, Some(x)) => x.to_string(),
        _ => d.to_string(),
    }
}

fn text<'a>(s: &str) -> Value<'a> {
    Value::Str(Rc::from(s))
}

/// A variant with named fields: `Fs.Error.NotFound { path }`.
fn error<'a>(owner: &str, variant: &str, fields: &[(&str, Value<'a>)]) -> Value<'a> {
    let fields = fields
        .iter()
        .map(|(n, v)| (n.to_string(), v.clone()))
        .collect();
    data(&format!("{owner}::{variant}"), owner, fields)
}

fn ok<'a>(v: Value<'a>) -> Value<'a> {
    wrap(ty::RESULT, "Ok", Some(v))
}

fn err<'a>(v: Value<'a>) -> Value<'a> {
    wrap(ty::RESULT, "Err", Some(v))
}

impl<'e, 'a> Interp<'e, 'a> {
    /// The fake file system (D081): files in memory; a capability only sees
    /// the files under its scope.
    fn fs(
        &mut self,
        name: &str,
        (kind, scope): (&str, &str),
        arg: &dyn Fn(usize) -> Option<Value<'a>>,
        caller: usize,
        span: Span,
    ) -> R<'a, Value<'a>> {
        let Some(Value::Str(given)) = arg(0) else {
            return match name {
                "read_only" => Ok(Value::Cap(Rc::from(FS_READ), Rc::from(scope))),
                _ => fail(format!("`{name}` needs a path"), caller, span),
            };
        };
        let denied = || {
            err(error(
                FS_ERROR,
                "PermissionDenied",
                &[("path", text(&given))],
            ))
        };
        let Some(path) = fake_path(scope, &given) else {
            if name == "within" {
                let message = format!("`within` cannot leave its directory: {given}");
                return fail(message, caller, span);
            }
            return Ok(denied());
        };
        let not_found = || err(error(FS_ERROR, "NotFound", &[("path", text(&given))]));
        if self.host == Host::Real && name != "within" {
            return real_fs(name, &path, &given, arg, caller, span);
        }
        Ok(match name {
            "within" => Value::Cap(Rc::from(kind), Rc::from(path.as_str())),
            "read" => match self.files.get(&path) {
                Some(t) => ok(text(t)),
                None => not_found(),
            },
            "read_bytes" => match self.files.get(&path) {
                Some(t) => ok(Value::Bytes(Rc::from(t.as_bytes()))),
                None => not_found(),
            },
            "write" => match arg(1) {
                Some(Value::Str(t)) => {
                    self.files.insert(path, t.to_string());
                    ok(unit())
                }
                _ => return fail("`write` needs text", caller, span),
            },
            "remove" => match self.files.remove(&path) {
                Some(_) => ok(unit()),
                None => not_found(),
            },
            "list" => {
                let prefix = if path.is_empty() {
                    String::new()
                } else {
                    format!("{path}/")
                };
                let mut names: Vec<String> = self
                    .files
                    .keys()
                    .filter_map(|k| k.strip_prefix(&prefix))
                    .map(|rest| rest.split('/').next().unwrap_or(rest).to_string())
                    .collect();
                names.dedup();
                if names.is_empty() && !path.is_empty() {
                    not_found()
                } else {
                    ok(Value::List(Rc::new(
                        names.iter().map(|n| text(n)).collect(),
                    )))
                }
            }
            _ => {
                return fail(
                    format!("`{name}` is not available in the interpreter"),
                    caller,
                    span,
                );
            }
        })
    }

    /// `Console`: the terminal under `writ run`, a recorder in tests.
    fn console(
        &mut self,
        name: &str,
        arg: &dyn Fn(usize) -> Option<Value<'a>>,
        caller: usize,
        span: Span,
    ) -> R<'a, Value<'a>> {
        use std::io::Write;
        let given = match arg(0) {
            Some(Value::Str(t)) => t.to_string(),
            _ => String::new(),
        };
        let real = self.host == Host::Real;
        Ok(match name {
            "print" if real => {
                println!("{given}");
                unit()
            }
            "write" if real => {
                print!("{given}");
                let _ = std::io::stdout().flush();
                unit()
            }
            "error" if real => {
                eprintln!("{given}");
                unit()
            }
            "read_line" if real => {
                let mut line = String::new();
                match std::io::stdin().read_line(&mut line) {
                    Ok(0) | Err(_) => wrap(ty::OPTION, "None", None),
                    Ok(_) => {
                        let line = line.strip_suffix('\n').unwrap_or(&line);
                        let line = line.strip_suffix('\r').unwrap_or(line);
                        wrap(ty::OPTION, "Some", Some(text(line)))
                    }
                }
            }
            "print" => {
                self.console.out.push_str(&given);
                self.console.out.push('\n');
                unit()
            }
            "write" => {
                self.console.out.push_str(&given);
                unit()
            }
            "error" => {
                self.console.err.push_str(&given);
                self.console.err.push('\n');
                unit()
            }
            "read_line" => match self.console.input.pop_front() {
                Some(line) => wrap(ty::OPTION, "Some", Some(text(&line))),
                None => wrap(ty::OPTION, "None", None),
            },
            "feed" => {
                self.console.input.extend(given.lines().map(str::to_string));
                unit()
            }
            "output" => text(&self.console.out),
            "errors" => text(&self.console.err),
            _ => {
                return fail(
                    format!("`{name}` is not available in the interpreter"),
                    caller,
                    span,
                );
            }
        })
    }

    /// `Env`: the process's arguments and variables under `writ run`, a fake
    /// in tests. A scope from `only` lists the visible variables.
    fn environment(
        &mut self,
        name: &str,
        scope: &str,
        arg: &dyn Fn(usize) -> Option<Value<'a>>,
        caller: usize,
        span: Span,
    ) -> R<'a, Value<'a>> {
        let visible = |var: &str| match scope.strip_prefix(ENV_ONLY) {
            Some(names) => names.split('\n').any(|n| n == var),
            None => true,
        };
        let strings = |v: Option<Value<'a>>| -> Vec<String> {
            match v {
                Some(Value::List(items)) => items
                    .iter()
                    .filter_map(|i| match i {
                        Value::Str(s) => Some(s.to_string()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            }
        };
        let given = match arg(0) {
            Some(Value::Str(t)) => t.to_string(),
            _ => String::new(),
        };
        let real = self.host == Host::Real;
        Ok(match name {
            "args" => Value::List(Rc::new(self.args.iter().map(|a| text(a)).collect())),
            "vars" => {
                let mut pairs: Vec<(String, String)> = if real {
                    std::env::vars().collect()
                } else {
                    self.vars
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect()
                };
                pairs.retain(|(k, _)| visible(k));
                pairs.sort();
                Value::Map(Rc::new(
                    pairs.iter().map(|(k, v)| (text(k), text(v))).collect(),
                ))
            }
            "get" => {
                let found = match visible(&given) {
                    true if real => std::env::var(&given).ok(),
                    true => self.vars.get(&given).cloned(),
                    false => None,
                };
                match found {
                    Some(v) => wrap(ty::OPTION, "Some", Some(text(&v))),
                    None => wrap(ty::OPTION, "None", None),
                }
            }
            "only" => {
                let names: Vec<String> =
                    strings(arg(0)).into_iter().filter(|n| visible(n)).collect();
                Value::Cap(
                    Rc::from(ENV),
                    Rc::from(format!("{ENV_ONLY}{}", names.join("\n")).as_str()),
                )
            }
            "set" => {
                if let Some(Value::Str(v)) = arg(1) {
                    self.vars.insert(given, v.to_string());
                }
                unit()
            }
            "set_args" => {
                self.args = strings(arg(0));
                unit()
            }
            _ => {
                return fail(
                    format!("`{name}` is not available in the interpreter"),
                    caller,
                    span,
                );
            }
        })
    }

    /// Runs `main` with the capabilities it declares, and says how it ended.
    pub(crate) fn run_main(&mut self, def: &DefId) -> Ending {
        let Some(Item::Fn { module, sig }) = self.env.items.get(def) else {
            return Ending::Error("no `main` to run".to_string());
        };
        let (module, sig) = (*module, *sig);
        let mut values = Vec::new();
        for p in &sig.params {
            if let Param::Named { ty, .. } = p {
                let cap = match self.env.lower(module, ty) {
                    Ty::Named(def, _) => def.0,
                    other => other.to_string(),
                };
                values.push((None, Value::Cap(Rc::from(cap.as_str()), Rc::from(""))));
            }
        }
        let callable = Callable {
            module,
            sig,
            body: self.fn_body(def),
            owner: String::new(),
        };
        let v = match self.invoke(&callable, None, values, sig.name.span, module) {
            Ok((v, _, _)) | Err(Flow::Return(v)) => v,
            Err(Flow::Fail(f)) => {
                return Ending::Failed {
                    message: f.message,
                    module: f.module,
                    span: f.span,
                };
            }
            Err(Flow::Break | Flow::Continue) => unit(),
        };
        match (ctor_name(&v), &v) {
            (Some("Err"), _) => Ending::Error(payload(&v).unwrap_or_else(unit).to_string()),
            (_, Value::Data { owner, fields, .. }) if &**owner == ENV_EXIT => {
                let code = fields.iter().find_map(|(n, x)| match x {
                    Value::Int(c) if n == "code" => Some(*c as i32),
                    _ => None,
                });
                Ending::Status(code.unwrap_or(0))
            }
            _ => Ending::Status(0),
        }
    }

    /// The fake network: `stub` records a response; a request gets the
    /// response stubbed for its URL, or `Unreachable`.
    fn net(&mut self, name: &str, arg: &dyn Fn(usize) -> Option<Value<'a>>) -> R<'a, Value<'a>> {
        let url = match arg(0) {
            Some(Value::Str(u)) => u.to_string(),
            _ => String::new(),
        };
        if name == "stub" {
            self.stubs.retain(|(u, _)| *u != url);
            self.stubs.push((url, arg(1).unwrap_or_else(unit)));
            return Ok(unit());
        }
        Ok(match self.stubs.iter().find(|(u, _)| *u == url) {
            Some((_, response)) => ok(response.clone()),
            None => {
                let message = text(&format!("no response stubbed for {url}"));
                err(error(NET_ERROR, "Unreachable", &[("message", message)]))
            }
        })
    }
}

/// An integer value: `Int` when it fits in 128 bits, `Big` otherwise.
fn normal<'a>(n: BigInt) -> Value<'a> {
    match n.to_i128() {
        Some(small) => Value::Int(small),
        None => Value::Big(Rc::new(n)),
    }
}

fn big_of(v: &Value) -> Option<BigInt> {
    match v {
        Value::Int(n) => Some(BigInt::from_i128(*n)),
        Value::Big(n) => Some((**n).clone()),
        _ => None,
    }
}

/// An integer literal of any size (hexadecimal and binary up to 128 bits).
fn int_literal<'a>(text: &str) -> Option<Value<'a>> {
    match parse_int(text) {
        Some(n) => Some(Value::Int(n)),
        None => BigInt::parse(&text.replace('_', "")).map(normal),
    }
}

pub(crate) fn parse_int(text: &str) -> Option<i128> {
    let t = text.replace('_', "");
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i128::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        i128::from_str_radix(bin, 2).ok()
    } else {
        t.parse().ok()
    }
}

fn compare(op: BinOp, a: &Value, b: &Value) -> Option<bool> {
    use std::cmp::Ordering::*;
    let ord = match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Int(_) | Value::Big(_), Value::Int(_) | Value::Big(_)) => {
            big_of(a)?.cmp(&big_of(b)?)
        }
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(y)?,
        (Value::Str(x), Value::Str(y)) => x.cmp(y),
        _ => {
            return match op {
                BinOp::Eq => Some(a == b),
                BinOp::Ne => Some(a != b),
                _ => None,
            };
        }
    };
    Some(match op {
        BinOp::Eq => ord == Equal,
        BinOp::Ne => ord != Equal,
        BinOp::Lt => ord == Less,
        BinOp::Le => ord != Greater,
        BinOp::Gt => ord == Greater,
        BinOp::Ge => ord != Less,
        _ => return None,
    })
}

/// Every `old(e)` call inside an expression.
pub(crate) fn find_olds<'a>(env: &Env, m: usize, e: &'a Expr, out: &mut Vec<&'a Expr>) {
    match &e.kind {
        ExprKind::Call { callee, args } => {
            if env
                .def_at(m, callee.span)
                .is_some_and(|d| d.0 == "builtin::old")
            {
                out.push(e);
                return;
            }
            find_olds(env, m, callee, out);
            args.iter().for_each(|a| find_olds(env, m, &a.value, out));
        }
        ExprKind::Unary { operand, .. } | ExprKind::Try(operand) => find_olds(env, m, operand, out),
        ExprKind::Binary { lhs, rhs, .. } => {
            find_olds(env, m, lhs, out);
            find_olds(env, m, rhs, out);
        }
        ExprKind::Field { base, .. } => find_olds(env, m, base, out),
        ExprKind::List(items) => items.iter().for_each(|i| find_olds(env, m, i, out)),
        ExprKind::Record { fields, .. } | ExprKind::With { fields, .. } => {
            fields
                .iter()
                .for_each(|fi| find_olds(env, m, &fi.value, out));
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- property-based testing

/// Calls every public function of `modules` with generated inputs that satisfy
/// its parameter refinements and `requires`, and reports the first input (after
/// shrinking) for which the call breaks a contract: its own `ensures` or result
/// refinement, a callee's `requires`, an `assert`, an `unwrap`...
pub(crate) fn run_properties(
    interp: &mut Interp,
    modules: &[usize],
    opts: PropertyOptions,
) -> Vec<TestOutcome> {
    let env = interp.env;
    let mut rng = Rng(opts.seed | 1);
    let mut out = Vec::new();
    for &m in modules {
        for decl in &env.modules[m].ast.decls {
            if let DeclKind::Fn(f) = &decl.kind
                && decl.public
            {
                let (result, cases) = interp.property(m, f, opts.cases, &mut rng);
                out.push(TestOutcome {
                    module: m,
                    name: f.sig.name.name.clone(),
                    result,
                    cases,
                });
            }
        }
    }
    out
}

/// Deterministic xorshift generator, so a failing input can be reproduced with `--seed`.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }

    fn int(&mut self, lo: i128, hi: i128) -> i128 {
        // Wide ranges (past 64 bits, or the whole of i128) take two draws.
        let span = (hi as u128).wrapping_sub(lo as u128).wrapping_add(1);
        if let Ok(n) = u64::try_from(span) {
            return lo + self.below(n) as i128;
        }
        let wide = (u128::from(self.next()) << 64) | u128::from(self.next());
        if span == 0 {
            wide as i128
        } else {
            lo.wrapping_add((wide % span) as i128)
        }
    }
}

const MAX_SHRINKS: usize = 200;

impl<'e, 'a> Interp<'e, 'a> {
    fn property(
        &mut self,
        m: usize,
        f: &'a FnDecl,
        cases: usize,
        rng: &mut Rng,
    ) -> (Outcome, usize) {
        if f.sig.generics.iter().any(|g| !g.bounds.is_empty()) {
            let why = "generic parameters with bounds are not generated yet".to_string();
            return (Outcome::Skipped(why), 0);
        }
        let params: Vec<(&'a Ident, &'a Type, Ty)> = f
            .sig
            .params
            .iter()
            .filter_map(|p| match p {
                Param::Named { name, ty, .. } => Some((name, ty, self.env.lower(m, ty))),
                _ => None,
            })
            .collect();
        let mut hints = Vec::new();
        for (_, ty, _) in &params {
            type_ints(ty, &mut hints);
        }
        for r in &f.sig.requires {
            expr_ints(r, &mut hints);
        }
        let mut valid = 0;
        let mut tries = 0;
        while valid < cases && tries < cases * 50 {
            tries += 1;
            let mut args = Vec::new();
            for (_, _, t) in &params {
                match self.generate(t, &hints, rng, 0) {
                    Some(v) => args.push(v),
                    None => {
                        let why = format!("cannot generate a `{t}`");
                        return (Outcome::Skipped(why), 0);
                    }
                }
            }
            if !self.valid_input(m, f, &params, &args) {
                continue;
            }
            valid += 1;
            if let Some(failure) = self.try_call(m, f, &params, &args) {
                // Running out of steps is not a broken contract: try another input.
                if is_resource_limit(&failure.message) {
                    valid -= 1;
                    continue;
                }
                let (args, failure) = self.shrink(m, f, &params, args, failure);
                let shown: Vec<String> = params
                    .iter()
                    .zip(&args)
                    .map(|((n, _, _), v)| format!("{}: {}", n.name, show(v)))
                    .collect();
                let message = format!("{} (with {})", failure.message, shown.join(", "));
                return (
                    Outcome::Failed {
                        message,
                        module: failure.module,
                        span: failure.span,
                    },
                    valid,
                );
            }
        }
        if valid == 0 {
            let why = format!("no generated input satisfied the preconditions in {tries} tries");
            return (Outcome::Skipped(why), 0);
        }
        (Outcome::Passed, valid)
    }

    /// True if `args` satisfy the parameter refinements and `requires`.
    fn valid_input(
        &mut self,
        m: usize,
        f: &'a FnDecl,
        params: &[(&'a Ident, &'a Type, Ty)],
        args: &[Value<'a>],
    ) -> bool {
        self.fuel = FUEL;
        self.depth = 0;
        let mut frame = Frame {
            module: m,
            ..Frame::default()
        };
        for ((name, ty, _), v) in params.iter().zip(args) {
            if self.refinement_of(&mut frame, ty, v, &name.name).is_err() || !self.valid_value(m, v)
            {
                return false;
            }
            frame
                .locals
                .insert(format!("local:{}", name.span.lo), v.clone());
        }
        f.sig
            .requires
            .iter()
            .all(|r| matches!(self.truth(&mut frame, r), Ok(true)))
    }

    /// True if every record inside `v` satisfies its field refinements and invariants.
    fn valid_value(&mut self, m: usize, v: &Value<'a>) -> bool {
        match v {
            Value::Data { fields, .. } => {
                fields.iter().all(|(_, x)| self.valid_value(m, x))
                    && self.field_refinements(v, m, Span::default()).is_ok()
                    && self.invariants(v, m, Span::default()).is_ok()
            }
            Value::List(items) => items.iter().all(|x| self.valid_value(m, x)),
            Value::Map(entries) => entries
                .iter()
                .all(|(k, x)| self.valid_value(m, k) && self.valid_value(m, x)),
            Value::Set(items) => items.iter().all(|x| self.valid_value(m, x)),
            _ => true,
        }
    }

    fn try_call(
        &mut self,
        m: usize,
        f: &'a FnDecl,
        params: &[(&'a Ident, &'a Type, Ty)],
        args: &[Value<'a>],
    ) -> Option<Failure> {
        self.fuel = FUEL;
        self.depth = 0;
        self.reset_fakes();
        let callable = Callable {
            module: m,
            sig: &f.sig,
            body: Some(&f.body),
            owner: String::new(),
        };
        let labelled = params
            .iter()
            .zip(args)
            .map(|((n, _, _), v)| (Some(n.name.as_str()), v.clone()))
            .collect();
        match self.invoke(&callable, None, labelled, f.sig.name.span, m) {
            Err(Flow::Fail(failure)) => Some(failure),
            _ => None,
        }
    }

    /// Simplifies a failing input while it stays valid and still fails.
    fn shrink(
        &mut self,
        m: usize,
        f: &'a FnDecl,
        params: &[(&'a Ident, &'a Type, Ty)],
        mut args: Vec<Value<'a>>,
        mut failure: Failure,
    ) -> (Vec<Value<'a>>, Failure) {
        let mut steps = 0;
        'outer: while steps < MAX_SHRINKS {
            for i in 0..args.len() {
                for candidate in simpler(&args[i]) {
                    steps += 1;
                    let mut next = args.clone();
                    next[i] = candidate;
                    if !self.valid_input(m, f, params, &next) {
                        continue;
                    }
                    if let Some(fl) = self.try_call(m, f, params, &next) {
                        args = next;
                        failure = fl;
                        continue 'outer;
                    }
                }
            }
            break;
        }
        (args, failure)
    }

    fn generate(&self, t: &Ty, hints: &[i128], rng: &mut Rng, depth: usize) -> Option<Value<'a>> {
        let (def, args) = match t {
            Ty::Named(def, args) => (def, args.as_slice()),
            // An unbounded type parameter is tested at `Int`.
            Ty::Param(..) => {
                return self.generate(&Ty::prim(ty::INT), hints, rng, depth);
            }
            _ => return None,
        };
        let v = match def.0.as_str() {
            ty::INT => {
                // Now and then a value past 64 bits: `Int` has no fixed width (D057).
                if rng.below(20) == 0 {
                    let huge = BigInt::from_i128(i128::MAX).mul(&BigInt::from_i128(rng.int(-9, 9)));
                    return Some(normal(huge));
                }
                let n = match (rng.below(3), hints.is_empty()) {
                    (0, false) => hints[rng.below(hints.len() as u64) as usize] + rng.int(-1, 1),
                    (1, _) => rng.int(-3, 3),
                    _ => rng.int(-100, 100),
                };
                Value::Int(n)
            }
            ty::FLOAT => Value::Float(rng.int(-1000, 1000) as f64 / 10.0),
            ty::BOOL => Value::Bool(rng.below(2) == 0),
            ty::STRING => {
                const CHARS: &[u8] = b"ab z09-";
                let len = rng.below(6) as usize;
                let text: String = (0..len)
                    .map(|_| CHARS[rng.below(CHARS.len() as u64) as usize] as char)
                    .collect();
                Value::Str(Rc::from(text.as_str()))
            }
            ty::LIST => {
                let len = if depth > 3 { 0 } else { rng.below(6) as usize };
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.generate(args.first()?, hints, rng, depth + 1)?);
                }
                Value::List(Rc::new(items))
            }
            "std.collections::Map" => {
                let len = if depth > 3 { 0 } else { rng.below(4) as usize };
                let mut entries: Vec<(Value, Value)> = Vec::new();
                for _ in 0..len {
                    let k = self.generate(args.first()?, hints, rng, depth + 1)?;
                    let v = self.generate(args.get(1)?, hints, rng, depth + 1)?;
                    entries.retain(|(k2, _)| *k2 != k);
                    entries.push((k, v));
                }
                Value::Map(Rc::new(entries))
            }
            ty::SET => {
                let len = if depth > 3 { 0 } else { rng.below(4) as usize };
                let mut items: Vec<Value> = Vec::new();
                for _ in 0..len {
                    let x = self.generate(args.first()?, hints, rng, depth + 1)?;
                    if !items.contains(&x) {
                        items.push(x);
                    }
                }
                Value::Set(Rc::new(items))
            }
            _ => return self.generate_item(def, args, hints, rng, depth),
        };
        Some(v)
    }

    fn generate_item(
        &self,
        def: &DefId,
        args: &[Ty],
        hints: &[i128],
        rng: &mut Rng,
        depth: usize,
    ) -> Option<Value<'a>> {
        let map = self.env.subst_for(def, args);
        match self.env.items.get(def)? {
            Item::Record { .. } => {
                let mut fields = Vec::new();
                for (name, t) in self.env.fields(def)? {
                    fields.push((name, self.generate(&t.subst(&map), hints, rng, depth + 1)?));
                }
                Some(data(&def.0, &def.0, fields))
            }
            Item::Enum { module, decl } => {
                let candidates: Vec<usize> = if depth > 3 {
                    let plain: Vec<usize> = (0..decl.variants.len())
                        .filter(|&i| matches!(decl.variants[i].payload, VariantPayload::Unit))
                        .collect();
                    if plain.is_empty() {
                        (0..decl.variants.len()).collect()
                    } else {
                        plain
                    }
                } else {
                    (0..decl.variants.len()).collect()
                };
                let index = *candidates.get(rng.below(candidates.len() as u64) as usize)?;
                let v = &decl.variants[index];
                let id = format!("{}::{}", def.0, v.name.name);
                let fields = match &v.payload {
                    VariantPayload::Unit => Vec::new(),
                    VariantPayload::Positional(t) => {
                        let t = self.env.lower(*module, t).subst(&map);
                        vec![("0".to_string(), self.generate(&t, hints, rng, depth + 1)?)]
                    }
                    VariantPayload::Fields(_) => {
                        let mut out = Vec::new();
                        for (name, t) in self.env.fields(&DefId(id.clone()))? {
                            out.push((name, self.generate(&t.subst(&map), hints, rng, depth + 1)?));
                        }
                        out
                    }
                };
                Some(data(&id, &def.0, fields))
            }
            Item::Extern { .. }
                if self
                    .env
                    .implements(def, &DefId("std.prelude::Capability".to_string())) =>
            {
                Some(Value::Cap(Rc::from(def.0.as_str()), Rc::from("")))
            }
            _ => None,
        }
    }
}

/// Candidate simplifications of a value, simplest first.
fn simpler<'a>(v: &Value<'a>) -> Vec<Value<'a>> {
    match v {
        Value::Int(n) if *n != 0 => {
            let mut out = vec![Value::Int(0), Value::Int(n / 2), Value::Int(n - n.signum())];
            out.dedup();
            out.retain(|c| c != v);
            out
        }
        Value::Big(_) => vec![Value::Int(0)],
        Value::Bool(true) => vec![Value::Bool(false)],
        Value::Str(s) if !s.is_empty() => {
            let shorter: String = s.chars().take(s.chars().count() - 1).collect();
            vec![
                Value::Str(Rc::from("")),
                Value::Str(Rc::from(shorter.as_str())),
            ]
        }
        Value::List(xs) if !xs.is_empty() => {
            let mut out = vec![Value::List(Rc::new(Vec::new()))];
            out.push(Value::List(Rc::new(xs[1..].to_vec())));
            out.push(Value::List(Rc::new(xs[..xs.len() - 1].to_vec())));
            for (i, x) in xs.iter().enumerate() {
                for smaller in simpler(x) {
                    let mut ys = (**xs).clone();
                    ys[i] = smaller;
                    out.push(Value::List(Rc::new(ys)));
                }
            }
            out
        }
        Value::Data {
            ctor,
            owner,
            fields,
        } if !fields.is_empty() => {
            let mut out = Vec::new();
            for (i, (_, x)) in fields.iter().enumerate() {
                for smaller in simpler(x) {
                    let mut fs = (**fields).clone();
                    fs[i].1 = smaller;
                    out.push(Value::Data {
                        ctor: ctor.clone(),
                        owner: owner.clone(),
                        fields: Rc::new(fs),
                    });
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// A value as Writ source, for counterexamples.
fn show(v: &Value) -> String {
    match v {
        Value::Str(s) => crate::token::quote(s),
        Value::List(xs) => format!("[{}]", xs.iter().map(show).collect::<Vec<_>>().join(", ")),
        other => other.to_string(),
    }
}

/// Integer constants in a type's refinements, to aim generation at boundaries.
fn type_ints(t: &Type, out: &mut Vec<i128>) {
    match &t.kind {
        TypeKind::Refined { base, refinement } => {
            type_ints(base, out);
            refinement_ints(refinement, out);
        }
        TypeKind::Named { args, .. } => args.iter().for_each(|a| type_ints(a, out)),
        TypeKind::Fn { .. } | TypeKind::Error => {}
    }
}

fn refinement_ints(r: &Refinement, out: &mut Vec<i128>) {
    match &r.kind {
        RefinementKind::Compare { value, .. } => expr_ints(value, out),
        RefinementKind::Range { lo, hi } => {
            expr_ints(lo, out);
            expr_ints(hi, out);
        }
        RefinementKind::Predicate { args, .. } => {
            args.iter().for_each(|a| expr_ints(&a.value, out))
        }
        RefinementKind::Not(inner) => refinement_ints(inner, out),
        RefinementKind::All(items) | RefinementKind::Any(items) => {
            items.iter().for_each(|i| refinement_ints(i, out))
        }
    }
}

fn expr_ints(e: &Expr, out: &mut Vec<i128>) {
    match &e.kind {
        ExprKind::Lit(Lit::Int(t)) => {
            if let Some(n) = parse_int(t) {
                out.push(n);
            }
        }
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
        } => {
            let mut inner = Vec::new();
            expr_ints(operand, &mut inner);
            out.extend(inner.into_iter().map(|n| -n));
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            expr_ints(lhs, out);
            expr_ints(rhs, out);
        }
        ExprKind::Call { args, .. } => args.iter().for_each(|a| expr_ints(&a.value, out)),
        _ => {}
    }
}

/// A `Float` method backed by the C library's function of the same meaning.
fn float_fn(name: &str, x: f64, other: Option<Value>) -> Option<f64> {
    let y = match other {
        Some(Value::Float(y)) => y,
        _ => f64::NAN,
    };
    Some(match name {
        "sqrt" => x.sqrt(),
        "exp" => x.exp(),
        "ln" => x.ln(),
        "log10" => x.log10(),
        "sin" => x.sin(),
        "cos" => x.cos(),
        "tan" => x.tan(),
        "asin" => x.asin(),
        "acos" => x.acos(),
        "atan" => x.atan(),
        "atan2" => x.atan2(y),
        "pow" => x.powf(y),
        "floor" => x.floor(),
        "ceil" => x.ceil(),
        "round" => x.round(),
        _ => return None,
    })
}

/// `Bits` operations on 64-bit words (`std.bits`); `b` is the shift for shifts.
pub(crate) fn bits(op: &str, a: u64, b: u64) -> u64 {
    let by = (b % 64) as u32;
    match op {
        "bit_and" => a & b,
        "bit_or" => a | b,
        "xor" => a ^ b,
        "bit_not" => !a,
        "shift_left" => a.checked_shl(by).unwrap_or(0),
        "shift_right" => a.checked_shr(by).unwrap_or(0),
        "rotate_left" => a.rotate_left(by),
        "rotate_right" => a.rotate_right(by),
        _ => u64::from(a.count_ones()),
    }
}

/// The least level shown (0 debug to 3 error) and whether records are JSON,
/// from `WRIT_LOG` (`info,json`): info by default, JSON when standard error
/// is not a terminal.
fn log_setting() -> (i128, bool) {
    use std::io::IsTerminal;
    let setting = std::env::var("WRIT_LOG").unwrap_or_default();
    let mut level = 1;
    let mut json = !std::io::stderr().is_terminal();
    for part in setting.split(',').map(str::trim) {
        match part {
            "debug" => level = 0,
            "info" => level = 1,
            "warn" => level = 2,
            "error" => level = 3,
            "json" => json = true,
            "text" => json = false,
            _ => {}
        }
    }
    (level, json)
}

/// `Net.Listen`: listening sockets by port and open connections by number
/// under `writ run`; in tests, the injected requests and the replies.
#[derive(Default)]
struct Listening {
    sockets: HashMap<i128, std::net::TcpListener>,
    connections: HashMap<i128, std::net::TcpStream>,
    next: i128,
    injected: std::collections::VecDeque<Vec<u8>>,
    replies: Vec<Vec<u8>>,
}

impl Listening {
    fn call<'a>(
        &mut self,
        name: &str,
        arg: &dyn Fn(usize) -> Option<Value<'a>>,
        real: bool,
    ) -> Value<'a> {
        let int = |v: Option<Value<'a>>| match v {
            Some(Value::Int(n)) => n,
            _ => 0,
        };
        let bytes = |v: Option<Value<'a>>| match v {
            Some(Value::Bytes(b)) => b.to_vec(),
            _ => Vec::new(),
        };
        match name {
            "spread" => Value::Int(0),
            "accept" => {
                let got = if real {
                    self.accept_real(int(arg(0)))
                } else {
                    Ok(self
                        .injected
                        .pop_front()
                        .map(|b| (0, b, "127.0.0.1:0".to_string())))
                };
                match got {
                    Ok(Some((id, b, peer))) => {
                        let incoming = Value::Data {
                            ctor: Rc::from("std.net::Net::Incoming"),
                            owner: Rc::from("std.net::Net::Incoming"),
                            fields: Rc::new(vec![
                                ("id".to_string(), Value::Int(id)),
                                ("bytes".to_string(), Value::Bytes(Rc::from(b.as_slice()))),
                                ("peer".to_string(), Value::Str(Rc::from(peer.as_str()))),
                            ]),
                        };
                        wrap(
                            ty::RESULT,
                            "Ok",
                            Some(wrap(ty::OPTION, "Some", Some(incoming))),
                        )
                    }
                    Ok(None) => wrap(ty::RESULT, "Ok", Some(wrap(ty::OPTION, "None", None))),
                    Err(e) => wrap(ty::RESULT, "Err", Some(Value::Str(Rc::from(e.as_str())))),
                }
            }
            "reply" => {
                let (id, out) = (int(arg(0)), bytes(arg(1)));
                if real {
                    use std::io::Write;
                    // This server closes every connection after its reply, so it says so.
                    if let Some(mut c) = self.connections.remove(&id) {
                        let _ = c.write_all(&closing(&out));
                    }
                } else {
                    self.replies.push(out);
                }
                unit()
            }
            "inject" => {
                self.injected.push_back(bytes(arg(1)));
                unit()
            }
            _ => Value::List(Rc::new(
                self.replies
                    .iter()
                    .map(|b| Value::Bytes(Rc::from(b.as_slice())))
                    .collect(),
            )),
        }
    }

    /// The next request on `port`: its connection number and bytes.
    fn accept_real(&mut self, port: i128) -> Result<Option<(i128, Vec<u8>, String)>, String> {
        use std::io::Read;
        let listener = match self.sockets.entry(port) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => e.insert(
                std::net::TcpListener::bind(("0.0.0.0", port as u16))
                    .map_err(|e| format!("cannot listen on port {port}: {e}"))?,
            ),
        };
        loop {
            let (mut stream, addr) = listener.accept().map_err(|e| e.to_string())?;
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(30)));
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
            let complete = loop {
                if let Some(head) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let length = content_length(&data[..head]);
                    if length > 16 << 20 {
                        break false;
                    }
                    if data.len() >= head + 4 + length {
                        data.truncate(head + 4 + length);
                        break true;
                    }
                } else if data.len() > 64 << 10 {
                    break false;
                }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break false,
                    Ok(n) => data.extend_from_slice(&chunk[..n]),
                }
            };
            if complete {
                self.next += 1;
                self.connections.insert(self.next, stream);
                return Ok(Some((self.next, data, addr.to_string())));
            }
        }
    }
}

/// The Content-Length a request's head declares, 0 if none.
fn content_length(head: &[u8]) -> usize {
    String::from_utf8_lossy(head)
        .split("\r\n")
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0)
}

/// Runs a program for `Process.run` under `writ run`: kind 0 when it ran
/// (with its status and output), 1 when it was not found, 2 when it took
/// longer than `ms` and was killed, 3 when it could not start.
fn run_program(
    program: &str,
    args: &[String],
    env: &[String],
    dir: &str,
    stdin: &[u8],
    ms: u64,
) -> (i128, i128, Vec<u8>, Vec<u8>, String) {
    use std::io::{Read, Write};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for pair in env {
        if let Some((k, v)) = pair.split_once('=') {
            cmd.env(k, v);
        }
    }
    if !dir.is_empty() {
        cmd.current_dir(dir);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (1, 0, Vec::new(), Vec::new(), String::new());
        }
        Err(e) => return (3, 0, Vec::new(), Vec::new(), e.to_string()),
    };
    let mut input = child.stdin.take();
    let given = stdin.to_vec();
    let writer = std::thread::spawn(move || {
        if let Some(i) = input.as_mut() {
            let _ = i.write_all(&given);
        }
    });
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(p) = out_pipe.as_mut() {
            let _ = p.read_to_end(&mut out);
        }
        out
    });
    let err_reader = std::thread::spawn(move || {
        let mut err = Vec::new();
        if let Some(p) = err_pipe.as_mut() {
            let _ = p.read_to_end(&mut err);
        }
        err
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(2)),
            Err(_) => break None,
        }
    };
    let _ = writer.join();
    let out = reader.join().unwrap_or_default();
    let err = err_reader.join().unwrap_or_default();
    match status {
        Some(s) => {
            let code = s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0));
            (0, i128::from(code), out, err, String::new())
        }
        None => (2, 0, out, err, String::new()),
    }
}

/// The database's tables, as JSON text by JSON key. Under `writ run` with
/// `WRIT_DB` set, each table is also a log file in that directory: `P`, key
/// and value, or `D` and key, separated by tabs, one change per line,
/// replayed when the table is first used (the same format built programs use).
#[derive(Default)]
struct Tables {
    tables: HashMap<String, TextTable>,
}

/// One table: its entries in key insertion order (`None` once deleted), and
/// where each key is.
#[derive(Default)]
struct TextTable {
    entries: Vec<Option<(String, String)>>,
    index: HashMap<String, usize>,
}

impl TextTable {
    fn get(&self, key: &str) -> Option<&String> {
        self.index
            .get(key)
            .and_then(|i| self.entries[*i].as_ref())
            .map(|(_, v)| v)
    }

    fn values(&self) -> impl Iterator<Item = &String> {
        self.entries.iter().flatten().map(|(_, v)| v)
    }

    fn apply(&mut self, key: &str, value: Option<&str>) {
        match (self.index.get(key).copied(), value) {
            (Some(i), Some(v)) => self.entries[i] = Some((key.to_string(), v.to_string())),
            (Some(i), None) => {
                self.entries[i] = None;
                self.index.remove(key);
            }
            (None, Some(v)) => {
                self.index.insert(key.to_string(), self.entries.len());
                self.entries.push(Some((key.to_string(), v.to_string())));
            }
            (None, None) => {}
        }
    }
}

impl Tables {
    fn log_path(name: &str) -> Option<std::path::PathBuf> {
        let dir = std::env::var_os("WRIT_DB")?;
        Some(std::path::Path::new(&dir).join(format!("{name}.log")))
    }

    fn open(&mut self, name: &str, real: bool) -> Result<&TextTable, String> {
        if !self.tables.contains_key(name) {
            let mut t = TextTable::default();
            if let Some(path) = Self::log_path(name).filter(|_| real) {
                match std::fs::read_to_string(&path) {
                    Ok(log) => {
                        let mut lines = 0;
                        for line in log.lines() {
                            lines += 1;
                            let mut parts = line.splitn(3, '\t');
                            match (parts.next(), parts.next(), parts.next()) {
                                (Some("P"), Some(k), Some(v)) => t.apply(k, Some(v)),
                                (Some("D"), Some(k), _) => t.apply(k, None),
                                _ => {}
                            }
                        }
                        // Rewrite a log mostly made of superseded changes.
                        if lines > 2 * t.index.len() + 64 {
                            let mut compact = String::new();
                            for (k, v) in t.entries.iter().flatten() {
                                compact.push_str(&format!("P\t{k}\t{v}\n"));
                            }
                            let tmp = path.with_extension("log.tmp");
                            if std::fs::write(&tmp, compact).is_ok() {
                                let _ = std::fs::rename(&tmp, &path);
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
                }
            }
            self.tables.insert(name.to_string(), t);
        }
        Ok(&self.tables[name])
    }

    fn change(
        &mut self,
        name: &str,
        key: &str,
        value: Option<&str>,
        real: bool,
    ) -> Result<(), String> {
        self.open(name, real)?;
        if let Some(path) = Self::log_path(name).filter(|_| real) {
            use std::io::Write;
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let line = match value {
                Some(v) => format!("P\t{key}\t{v}\n"),
                None => format!("D\t{key}\n"),
            };
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .and_then(|mut f| f.write_all(line.as_bytes()))
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        }
        if let Some(t) = self.tables.get_mut(name) {
            t.apply(key, value);
        }
        Ok(())
    }
}

/// An HTTP response with `Connection: close` in its head, added if missing.
fn closing(response: &[u8]) -> Vec<u8> {
    let Some(head) = response.windows(4).position(|w| w == b"\r\n\r\n") else {
        return response.to_vec();
    };
    let text = String::from_utf8_lossy(&response[..head]).to_ascii_lowercase();
    if text.contains("\r\nconnection:") {
        return response.to_vec();
    }
    let mut out = response[..head].to_vec();
    out.extend_from_slice(b"\r\nConnection: close");
    out.extend_from_slice(&response[head..]);
    out
}
