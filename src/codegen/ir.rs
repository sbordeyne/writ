//! Writ IR: the typed, explicit form a backend compiles. Every contract check
//! that `writ test` would run is an `If` + `Fail`; every value is a local or
//! a constant, so a backend never evaluates nested expressions. Control flow
//! stays structured (`If`, `Loop`), which suits both Cranelift and LLVM.
//!
//! Heap values (strings, records, enums, lists, capabilities) are reference
//! counted. The IR does not show the counts: a backend inserts them by one
//! rule. Every heap local owns its value, copying a local retains it,
//! assigning releases the old value, a callee owns its arguments, and a
//! function releases its locals when it returns.
//!
//! `Int` is exact (D099): a backend keeps small integers in a word and
//! switches to a counted big integer when one outgrows it.

use crate::span::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Int,
    Float,
    Bool,
    Unit,
    Str,
    /// A heap object whose type is `Program::types[n]`.
    Obj(usize),
}

impl Ty {
    /// True for values that live on the heap and are reference counted.
    pub fn is_heap(self) -> bool {
        matches!(self, Ty::Str | Ty::Obj(_))
    }

    /// True for values that may hold a counted object: heap values, and an
    /// `Int` that outgrew a word (a big integer).
    pub fn is_counted(self) -> bool {
        self.is_heap() || self == Ty::Int
    }
}

/// A heap type, monomorphised: `Option<Int>` and `Option<String>` differ.
#[derive(Clone, Debug, PartialEq)]
pub enum ObjType {
    /// A record (one variant) or an enum (one per variant).
    Data {
        name: String,
        /// The declaration's id (`std.prelude::Option`).
        def: String,
        record: bool,
        variants: Vec<Variant>,
    },
    List {
        item: Ty,
    },
    /// A capability. Its value is null, or for a narrowed `Env` the list of
    /// visible variable names.
    Cap {
        id: String,
    },
    /// A map: entries in insertion order, keys compared with `==`.
    Map {
        key: Ty,
        value: Ty,
    },
    /// An interface. Its values are objects of the types implementing it,
    /// told apart by their type number (`Rvalue::TypeId`).
    Iface {
        id: String,
    },
    /// Bytes, laid out as a string is.
    Bytes,
    /// A set: distinct items in insertion order, stored as a map to `Unit`.
    Set {
        item: Ty,
    },
    /// A function type `fn(params) -> ret`. Its values are closures.
    Fn {
        params: Vec<Ty>,
        ret: Ty,
    },
    /// The closure a lambda makes: the code's address in slot 0, then the
    /// captured values. Its code takes the closure, then the arguments.
    Closure {
        captures: Vec<Ty>,
    },
}

impl ObjType {
    /// The type of field `index` of `variant`, for records, enums and closures.
    pub fn field(&self, variant: usize, index: usize) -> Option<Ty> {
        match self {
            ObjType::Data { variants, .. } => variants
                .get(variant)
                .and_then(|v| v.fields.get(index))
                .map(|f| f.1),
            ObjType::Closure { captures } if index > 0 => captures.get(index - 1).copied(),
            ObjType::Closure { .. } => Some(Ty::Unit),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub name: String,
    /// A positional payload is the single field `0`.
    pub fields: Vec<(String, Ty)>,
}

/// A local variable of the function, by index into `Func::locals`.
pub type Local = usize;

#[derive(Clone, Debug, PartialEq)]
pub enum Operand {
    Local(Local),
    Int(i128),
    Float(f64),
    Bool(bool),
    Unit,
    /// A string literal: a static object, never freed.
    Str(String),
    /// The null heap value: a capability without state.
    Null,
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

impl Site {
    /// The call that applies a function value, known only at run time: a
    /// named function used as a value blames its preconditions on it, as
    /// `writ test` does. Each closure call records its own site for this.
    pub fn applied() -> Site {
        Site {
            module: usize::MAX,
            span: Span::default(),
            location: String::new(),
        }
    }

    pub fn is_applied(&self) -> bool {
        self.module == usize::MAX
    }
}

/// Operations the runtime library performs. Arguments are borrowed; a heap
/// result is owned by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtOp {
    /// A runtime function taking the arguments as they are (plus, when `list`
    /// is set, the descriptor of the list it builds): it returns an object, an
    /// `Int` word, or a `Bool` as 0 or 1.
    Native {
        name: &'static str,
        list: Option<usize>,
    },
    /// Unicode scalar values in a string.
    StrLen,
    /// `text.to_int()`, a `Result<Int, String>` of type `n`.
    StrToInt(usize),
    /// `text.chars()`, a `List<String>` of type `n`.
    StrChars(usize),
    /// `text.to_float()`, a `Result<Float, String>` of type `n`.
    StrToFloat(usize),
    /// `text.codes()`, a `List<Int>` of type `n`.
    StrCodes(usize),
    /// `String.from_codes(codes)`, an `Option<String>` of type `n`.
    StrFromCodes(usize),
    /// A value as the interpreter prints it, as a string.
    Display(Ty),
    /// `a, b`: -1, 0 or 1 as `compare` orders two values of the type.
    Compare(Ty),
    ListLen,
    /// `list, index`: the item, retained. The index is checked before.
    ListAt,
    /// `list, item`: a new list with the item added. In `Set(l, ..)` with
    /// `l` itself as the list, the list is updated in place when unique.
    ListPush,
    /// An empty list of type `Program::types[n]`.
    ListNew(usize),
    /// `list, index, item`, the index checked; in place like `ListPush`.
    ListSet,
    /// `list`, not empty; in place like `ListPush`.
    ListRemoveLast,
    /// An empty map of type `Program::types[n]`.
    MapNew(usize),
    /// `map, key`: an `Option` of type `n` with the value stored under key.
    MapGet(usize),
    /// `map, key, value`: a new map with key bound to value, moved last. In
    /// `Set(m, ..)` with `m` itself as the map, updated in place when unique.
    MapInsert,
    /// `map, key`: without key (also for sets).
    MapRemove,
    /// `map, key`: whether key is there (also for sets).
    MapContains,
    /// The number of entries (also for sets).
    MapLen,
    /// The keys (`0`) or values (`1`) of a map, as a list of type `n`.
    MapColumn(i64, usize),
    /// `items`: the set of type `n` of a list's distinct items.
    SetOf(usize),
    /// `set, item`: with item; in place like `MapInsert`.
    SetInsert,
    /// `a, b`: their union (0), intersection (1) or difference (2).
    SetCombine(i64),
    /// `a, b`: whether every item of a is in b.
    SetIsSubset,
    /// `value.hash()` for a value of the type.
    Hash(Ty),
    /// A `Data` document, briefly, as `Data.Error.found` shows it.
    DataDescribe,
    /// An `Int` as the nearest `Float`.
    IntToFloat,
    /// A libm function on floats: `sqrt`, `sin`, `pow` (two arguments), ...
    FloatMath(&'static str),
    /// `x.to_int()`, a `Result<Int, String>` of type `n`.
    FloatToInt(usize),
    /// A `std.bits` operation on two words (the second unused by `bit_not`
    /// and `count_ones`): 0 and, 1 or, 2 xor, 3 not, 4 shift left, 5 shift
    /// right, 6 rotate left, 7 rotate right, 8 count ones.
    Bits(i64),
    /// Float bits: 0 `to_bits`, 1 `from_bits`, 2 `to_bits32`, 3 `from_bits32`.
    FloatBits(i64),
    /// `Bytes.empty()`, `Bytes.of(items)` and `text.to_bytes()`.
    BytesEmpty,
    BytesOf,
    StrToBytes,
    /// `bytes.len()`; `bytes.at(i)`; `bytes.slice(from, to)`, checked before.
    BytesLen,
    BytesAt,
    BytesSlice,
    BytesConcat,
    /// The byte values, a list of type `n`.
    BytesToList(usize),
    /// `bytes.to_text()`, a `Result` of type `n`.
    BytesToText(usize),
    /// `log, level, text, json`: one log record (`std.log`).
    LogEmit,
    /// Tests only: the log records, a `List<String>` of type `n`.
    LogEntries(usize),
    ConsolePrint,
    ConsoleWrite,
    ConsoleError,
    /// The next line of input as an `Option<String>` of type `n`.
    ConsoleReadLine(usize),
    /// Tests only: `console.feed(text)`, `output()` and `errors()`.
    ConsoleFeed,
    ConsoleOutput,
    ConsoleErrors,
    /// Tests only: `env.set(name, value)` and `env.set_args(args)`.
    EnvSet,
    EnvSetArgs,
    /// The arguments, a `List<String>` of type `n`.
    EnvArgs(usize),
    /// `env, name`: an `Option<String>` of type `n`.
    EnvGet(usize),
    /// `env, names`: a narrowed `Env`.
    EnvOnly,
    /// `env`: the visible variables, a `Map<String, String>` of type `n`.
    EnvVars(usize),
    ClockNow,
    /// `clock.sleep(ms)`: waits, or moves the test clock forward.
    ClockSleep,
    /// `fs, path`: `Fs.read`, a `Result` of type `n`.
    FsRead(usize),
    /// `fs, path`: `Fs.read_bytes`, a `Result` of type `n`.
    FsReadBytes(usize),
    /// `fs, path, text`: `Fs.write`, a `Result` of type `n`.
    FsWrite(usize),
    /// `fs, dir`: `Fs.list`, a `Result` of type `n`.
    FsList(usize),
    /// `fs, path`: `Fs.remove`, a `Result` of type `n`.
    FsRemove(usize),
    /// `net, url, timeout` or, for a POST, `net, url, body, timeout`: a
    /// `Result` of type `res`.
    NetRequest {
        post: bool,
        res: usize,
    },
    /// Tests only: `net, url, response`.
    NetStub,
    /// `process, program, args, env, dir, stdin, timeout_ms`: a
    /// `std.process::Raw` of type `n`.
    ProcessSpawn(usize),
    /// Tests only: `process, program, output`.
    ProcessStub,
    /// A socket primitive of `std.net` (D281): runtime function `func` called
    /// with the arguments after the capability, then the descriptor of the
    /// `std.net::Raw` of type `raw` it returns; without `raw`, Unit.
    NetSocket {
        func: &'static str,
        raw: Option<usize>,
    },
    /// `listen, port`: the next request, a `Result<Option<Net.Incoming>,
    /// String>` of type `res`.
    ListenAccept(usize),
    /// `listen, id, bytes`: replies and closes the connection.
    ListenReply,
    /// Tests only: `listen, port, bytes` queues a request.
    ListenInject,
    /// Tests only: the replies so far, a `List<Bytes>` of type `n`.
    ListenReplies(usize),
    /// `db, table, key`: a `std.db::Found` of type `n`.
    DbLoad(usize),
    /// `db, table`: a `std.db::Rows` of type `n`.
    DbAll(usize),
    /// `db, table, key, value` and `db, table, key`: the reason they
    /// failed, or the empty string.
    DbStore,
    DbErase,
    /// `sql, path`: opens the SQLite database at path; the reason it
    /// failed, or the empty string.
    SqlConnect,
    /// `db, sql, cells, mode` (`db, sql, cells` when `read_only`): runs SQL,
    /// a `std.sql::Raw` of type `raw`.
    SqlRun {
        raw: usize,
        read_only: bool,
    },
    /// `fs, dir`: true when dir stays inside the capability's directory.
    FsInside,
    /// `fs, dir`: the capability narrowed to dir.
    FsWithin,
    /// `low, high`, with `low < high` checked before.
    RandomInt,
    /// Ends the program with an exit status.
    Exit,
    /// Prints `error: <value>` and ends the program with status 1.
    MainError(Ty),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Rvalue {
    Use(Operand),
    /// `ty` is the operands' type. Integer arithmetic fails at `site` on
    /// overflow or division by zero. On strings, `Add` concatenates and the
    /// comparisons order by bytes; on objects, `Eq` and `Ne` compare deeply.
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
    /// A call of `Program::funcs[func]`. It fails at `site` when calls nest
    /// too deep. `back[i]` receives the final value of the callee's i-th
    /// `var` parameter (`Func::outs`).
    Call {
        func: usize,
        args: Vec<Operand>,
        site: Site,
        back: Vec<Local>,
    },
    /// A new object of type `ty`, variant `variant`, owning its fields.
    New {
        ty: usize,
        variant: usize,
        fields: Vec<Operand>,
    },
    /// Field `index` of an object whose variant is known, retained.
    Field {
        obj: Operand,
        ty: usize,
        variant: usize,
        index: usize,
    },
    /// A copy of record `obj` (of type `ty`) with field `index` set to
    /// `value`. In `Set(l, ..)` with `l` itself as `obj`, the record is
    /// updated in place when unique.
    Update {
        obj: Operand,
        ty: usize,
        index: usize,
        value: Operand,
    },
    /// Field `index` of record `obj`, given up by the record when it is
    /// unique (its slot is left empty until an `Update` refills it), else a
    /// copy. Only for `x.f = x.f.push(..)`, which refills it at once.
    Take {
        obj: Operand,
        ty: usize,
        index: usize,
    },
    /// The variant number of an enum value.
    Tag(Operand),
    /// The type number (`Program::types` index) of a heap object.
    TypeId(Operand),
    /// A closure of type `ty` (an `ObjType::Closure`) running
    /// `Program::funcs[func]`, owning the captured values.
    Closure {
        ty: usize,
        func: usize,
        captures: Vec<Operand>,
    },
    /// A call of a closure whose type is `Program::types[fn_ty]` (an
    /// `ObjType::Fn`). It fails at `site` when calls nest too deep.
    CallClosure {
        closure: Operand,
        fn_ty: usize,
        args: Vec<Operand>,
        site: Site,
    },
    Runtime {
        op: RtOp,
        args: Vec<Operand>,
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
    /// Releases a local's value and clears it: nothing reads it afterwards
    /// until it is set again (`add_releases`).
    Release(Local),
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
    /// The `var` parameters (and `var self`), whose final values are
    /// returned after the result.
    pub outs: Vec<Local>,
}

/// What an executable runs: `main`, or one test chosen at startup.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub funcs: Vec<Func>,
    pub types: Vec<ObjType>,
    /// Functions taking no argument, by entry number.
    pub entries: Vec<usize>,
}

impl Program {
    /// True when the program handles a `Sql` capability, so it links SQLite.
    pub fn uses_sqlite(&self) -> bool {
        self.types
            .iter()
            .any(|t| matches!(t, ObjType::Cap { id } if id.starts_with("std.sql::")))
    }
}

/// Calls nested deeper than this fail, as in the interpreter.
pub const MAX_DEPTH: i64 = 2_000;

impl Rvalue {
    /// The operands the value reads.
    pub fn operands(&self) -> Vec<&Operand> {
        match self {
            Rvalue::Use(o) | Rvalue::Not(o) | Rvalue::Tag(o) | Rvalue::TypeId(o) => vec![o],
            Rvalue::Neg { operand, .. } => vec![operand],
            Rvalue::Binary { lhs, rhs, .. } => vec![lhs, rhs],
            Rvalue::Field { obj, .. } => vec![obj],
            Rvalue::Update { obj, value, .. } => vec![obj, value],
            Rvalue::Take { obj, .. } => vec![obj],
            Rvalue::Call { args, .. } | Rvalue::Runtime { args, .. } => args.iter().collect(),
            Rvalue::New { fields, .. } => fields.iter().collect(),
            Rvalue::Closure { captures, .. } => captures.iter().collect(),
            Rvalue::CallClosure { closure, args, .. } => {
                let mut all = vec![closure];
                all.extend(args);
                all
            }
        }
    }
}

/// Where a local is read and written: the innermost loop of each access
/// (0 outside loops).
#[derive(Default)]
struct Accesses {
    reads: Vec<usize>,
    writes: Vec<usize>,
}

/// The locals a backend may move out of instead of copying: read once, by a
/// `Use`, `Return` or another owning operand, and written only in the loop
/// that reads them, so no second read can see the moved-out value. The
/// backend clears a local it moves out of.
pub fn movable(f: &Func) -> Vec<bool> {
    let acc = accesses(f);
    acc.iter()
        .enumerate()
        .map(|(l, a)| {
            l != f.result && a.reads.len() == 1 && a.writes.iter().all(|w| *w == a.reads[0])
        })
        .collect()
}

/// The locals never read: a backend may release their value once set.
pub fn unread(f: &Func) -> Vec<bool> {
    let acc = accesses(f);
    acc.iter()
        .enumerate()
        .map(|(l, a)| l != f.result && a.reads.is_empty())
        .collect()
}

fn accesses(f: &Func) -> Vec<Accesses> {
    let mut acc: Vec<Accesses> = f.locals.iter().map(|_| Accesses::default()).collect();
    for p in &f.params {
        acc[*p].writes.push(0);
    }
    // `var` parameters are read again when they are returned.
    for o in &f.outs {
        acc[*o].reads.extend([0, 0]);
    }
    let mut loops = 0;
    walk(&f.body, 0, &mut loops, &mut acc);
    walk(&f.post, 0, &mut loops, &mut acc);
    acc
}

fn walk(stmts: &[Stmt], current: usize, loops: &mut usize, acc: &mut [Accesses]) {
    let read = |o: &Operand, acc: &mut [Accesses]| {
        if let Operand::Local(l) = o {
            acc[*l].reads.push(current);
        }
    };
    for s in stmts {
        match s {
            Stmt::Set(l, rv) => {
                for o in rv.operands() {
                    read(o, acc);
                }
                acc[*l].writes.push(current);
            }
            Stmt::If { cond, then, els } => {
                read(cond, acc);
                walk(then, current, loops, acc);
                walk(els, current, loops, acc);
            }
            Stmt::Loop { body, step } => {
                *loops += 1;
                let inner = *loops;
                walk(body, inner, loops, acc);
                walk(step, inner, loops, acc);
            }
            Stmt::Return(o) => read(o, acc),
            Stmt::Fail { message, .. } => {
                for part in message {
                    if let Part::Value(o, _) = part {
                        read(o, acc);
                    }
                }
            }
            Stmt::Break | Stmt::Continue | Stmt::Release(_) => {}
        }
    }
}

/// Every local a statement reads or writes, nested statements included.
fn mentioned(s: &Stmt, out: &mut Vec<Local>) {
    let operand = |o: &Operand, out: &mut Vec<Local>| {
        if let Operand::Local(l) = o {
            out.push(*l);
        }
    };
    match s {
        Stmt::Set(l, rv) => {
            out.push(*l);
            for o in rv.operands() {
                operand(o, out);
            }
            if let Rvalue::Call { back, .. } = rv {
                out.extend(back);
            }
        }
        Stmt::If { cond, then, els } => {
            operand(cond, out);
            then.iter().chain(els).for_each(|s| mentioned(s, out));
        }
        Stmt::Loop { body, step } => body.iter().chain(step).for_each(|s| mentioned(s, out)),
        Stmt::Return(o) => operand(o, out),
        Stmt::Fail { message, .. } => {
            for part in message {
                if let Part::Value(o, _) = part {
                    operand(o, out);
                }
            }
        }
        Stmt::Break | Stmt::Continue | Stmt::Release(_) => {}
    }
}

/// Releases each counted local right after the last statement that uses it,
/// when every use is in one statement list whose first use sets it: each run
/// of the list sets it before reading it, so nothing reads it released. A
/// value then becomes unique as soon as possible, and updates stay in place.
pub fn add_releases(f: &mut Func) {
    let mut total = vec![0usize; f.locals.len()];
    let mut all = Vec::new();
    for s in f.body.iter().chain(&f.post) {
        mentioned(s, &mut all);
    }
    for l in all {
        total[l] += 1;
    }
    let mut keep = vec![false; f.locals.len()];
    keep[f.result] = true;
    for l in f.params.iter().chain(&f.outs) {
        keep[*l] = true;
    }
    for (l, t) in f.locals.iter().enumerate() {
        keep[l] |= !t.is_counted();
    }
    release_in(&mut f.body, &total, &keep);
}

fn release_in(list: &mut Vec<Stmt>, total: &[usize], keep: &[bool]) {
    for s in list.iter_mut() {
        match s {
            Stmt::If { then, els, .. } => {
                release_in(then, total, keep);
                release_in(els, total, keep);
            }
            Stmt::Loop { body, step } => {
                release_in(body, total, keep);
                release_in(step, total, keep);
            }
            _ => {}
        }
    }
    let uses: Vec<Vec<Local>> = list
        .iter()
        .map(|s| {
            let mut out = Vec::new();
            mentioned(s, &mut out);
            out
        })
        .collect();
    let mut count = vec![0usize; total.len()];
    for u in &uses {
        for l in u {
            count[*l] += 1;
        }
    }
    let mut after: Vec<(usize, Local)> = Vec::new();
    for l in 0..total.len() {
        if keep[l] || count[l] == 0 || count[l] != total[l] {
            continue;
        }
        let first = uses.iter().position(|u| u.contains(&l));
        let sets_first = first.is_some_and(|i| match &list[i] {
            Stmt::Set(x, rv) => {
                *x == l
                    && !rv.operands().contains(&&Operand::Local(l))
                    && !matches!(rv, Rvalue::Call { back, .. } if back.contains(&l))
            }
            _ => false,
        });
        if let (true, Some(last)) = (sets_first, uses.iter().rposition(|u| u.contains(&l))) {
            after.push((last, l));
        }
    }
    after.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (i, l) in after {
        list.insert(i + 1, Stmt::Release(l));
    }
}
