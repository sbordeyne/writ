//! Lowering from the checked AST to Writ IR. It mirrors the interpreter: the
//! same checks, in the same order, with the same messages and locations, so a
//! compiled program fails exactly where `writ test` does. What the backend
//! cannot compile yet is reported as `Unsupported`, never guessed.
//!
//! Types and functions are monomorphised: each instantiation (`Option<Int>`,
//! `map` over `Int` to `String`) gets its own `ObjType` or `Func`. A lambda
//! becomes a closure object holding the values it captures, and its body a
//! function taking that closure first.

use super::ir::{
    Func, Local, ObjType, Op, Operand, Part, Program, RtOp, Rvalue, Site, Stmt, Ty, Variant,
};
use crate::ast::*;
use crate::resolve::DefId;
use crate::span::{LineIndex, Span};
use crate::types::env::{Env, Item};
use crate::types::ty::{self as checked, Ty as CheckedTy};
use crate::verify::bind_params;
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
    /// `main`: its capabilities are created, and its result becomes the exit status.
    Main(DefId),
    Test {
        module: usize,
        decl: &'a TestDecl,
    },
}

const CONSOLE: &str = "std.console::Console";
const LOG: &str = "std.log::Log";
const ENV: &str = "std.env::Env";
const CLOCK: &str = "std.time::Clock";
const RANDOM: &str = "std.random::Random";
const FS: &str = "std.fs::Fs";
const NET: &str = "std.net::Net";

/// The runtime function of a `std.net` socket primitive, and whether it
/// returns a `std.net::Raw` (D281).
fn net_socket_func(name: &str) -> (&'static str, bool) {
    match name {
        "lookup" => ("writ_net_lookup", true),
        "open" => ("writ_net_open", true),
        "transmit" => ("writ_net_transmit", true),
        "take" => ("writ_net_take", true),
        "sent_on" => ("writ_net_sent", true),
        "shut" => ("writ_net_shut", false),
        "script_peer" => ("writ_net_script", false),
        _ => ("writ_net_stub_lookup", false),
    }
}
const LISTEN: &str = "std.net::Net::Listen";
const PROCESS: &str = "std.process::Process";
const DB_READ: &str = "std.db::Db::Read";
const DB_WRITE: &str = "std.db::Db::Write";
const SQL: &str = "std.sql::Sql";
const SQL_DB: &str = "std.sql::Sql::Db";
const SQL_READ: &str = "std.sql::Sql::Read";
const FS_READ: &str = "std.fs::Fs::Read";
const ENV_EXIT: &str = "std.env::Env::Exit";
const CAPABILITY: &str = "std.prelude::Capability";
const MAP: &str = "std.collections::Map";
const SET: &str = "std.collections::Set";
const BYTES: &str = "std.prelude::Bytes";
const BITS: &str = "std.bits::Bits";
const SORTED: &str = "std.prelude::sorted";
const NONEMPTY: &str = "std.prelude::nonempty";
const FAIL: &str = "std.prelude::fail";

type Subst = HashMap<String, CheckedTy>;
/// An evaluated argument: its label, value and type.
type ArgValue = (Option<String>, Operand, Ty);

/// A key part naming an instantiation, stable across runs.
fn subst_key(subst: &Subst) -> String {
    let mut parts: Vec<String> = subst.iter().map(|(k, v)| format!("{k}={v:?}")).collect();
    parts.sort();
    format!("<{}>", parts.join(","))
}

pub(crate) struct Lowering<'e, 'a> {
    env: &'e Env<'a>,
    /// Obligations proved statically: their checks are not compiled.
    proven: &'e HashSet<(usize, Span)>,
    paths: &'e [String],
    lines: HashMap<usize, LineIndex<'a>>,
    funcs: Vec<Option<Func>>,
    calls: Vec<HashSet<usize>>,
    /// Functions by key: a function's id, or `Type#method` for a method.
    by_key: HashMap<String, usize>,
    failed: HashMap<usize, Unsupported>,
    types: Vec<ObjType>,
    /// Heap types by the checked type they come from.
    type_ids: HashMap<String, usize>,
    /// The generic parameters of each record or enum type, by type id, for
    /// lowering its declaration's checks (`Path<N, C>`'s invariant).
    data_substs: HashMap<usize, Subst>,
    /// Set while lowering a named function as a value: it checks its own
    /// preconditions, blaming the call that applies it (`Site::applied`).
    prologue: bool,
    /// Dispatchers of interfaces implemented by generic types: their bodies
    /// are built once every instance of those types is known.
    dispatchers: Vec<Dispatcher>,
}

/// One type a dispatcher tests for, and the method it calls for it.
struct Target<'a> {
    ty: usize,
    module: usize,
    sig: &'a FnSig,
    body: &'a Block,
    subst: Subst,
    /// The primitive inside the box, when the type is a box.
    primitive: Option<Ty>,
}

/// A function choosing the method of an interface value's type at run time,
/// for an interface some generic type implements.
struct Dispatcher {
    iface: DefId,
    method: String,
    /// The receiver, then the arguments in the method's order.
    params: Vec<Ty>,
    ret: Ty,
    func: usize,
    /// The closure type the dispatcher is called as.
    closure: usize,
    module: usize,
    span: Span,
    /// How many types existed when the body was last built.
    built: usize,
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
    /// The value `self` stands for in a record invariant.
    self_value: Option<Operand>,
    /// The function's return type, for `?`.
    ret: Ty,
    /// Generic parameters of a standard-library method, by id, while its
    /// contract is lowered for one receiver type.
    subst: HashMap<String, CheckedTy>,
    out: Vec<Vec<Stmt>>,
    callees: HashSet<usize>,
    /// The function being lowered and its `decreases` measure on entry.
    this: Option<(*const FnSig, Local)>,
    /// In `x = x.m(..)`: the call's span and `x`, which the call takes over.
    consume: Option<(Span, Local)>,
}

impl Cx {
    fn new(module: usize) -> Self {
        Cx {
            module,
            locals: Vec::new(),
            names: HashMap::new(),
            olds: HashMap::new(),
            result: None,
            self_value: None,
            ret: Ty::Unit,
            subst: HashMap::new(),
            out: vec![Vec::new()],
            callees: HashSet::new(),
            this: None,
            consume: None,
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

    /// `o` in a local of its own.
    fn hold(&mut self, ty: Ty, o: Operand) -> Local {
        let l = self.local(ty);
        self.emit(Stmt::Set(l, Rvalue::Use(o)));
        l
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

fn short(id: &str) -> &str {
    id.rsplit("::").next().unwrap_or(id)
}

/// A method call being lowered, its receiver already evaluated.
struct MethodCall<'a, 'o> {
    e: &'a Expr,
    base: &'a Expr,
    args: &'a [Arg],
    owner: &'o DefId,
    recv: Local,
    recv_ty: Ty,
    ret: Ty,
}

/// A method found in an `impl`.
struct MethodDecl<'a> {
    module: usize,
    sig: &'a FnSig,
    body: Option<&'a Block>,
    generics: Vec<String>,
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
            by_key: HashMap::new(),
            failed: HashMap::new(),
            prologue: false,
            dispatchers: Vec::new(),
            types: Vec::new(),
            type_ids: HashMap::new(),
            data_substs: HashMap::new(),
        }
    }

    /// Lowers the entry points and every function they reach. Each entry gets
    /// its number in the program, or the first construct that stops it.
    pub(crate) fn program(mut self, entries: &[EntryPoint<'a>]) -> (Program, Vec<R<usize>>) {
        let roots: Vec<R<usize>> = entries
            .iter()
            .map(|entry| match entry {
                EntryPoint::Main(def) => self.main(def),
                EntryPoint::Test { module, decl } => self.test(*module, decl),
            })
            .collect();
        // Dispatchers may meet new instances, which may need new dispatchers.
        loop {
            let stale: Vec<usize> = (0..self.dispatchers.len())
                .filter(|i| self.dispatchers[*i].built != self.types.len())
                .collect();
            if stale.is_empty() {
                break;
            }
            for i in stale {
                self.build_dispatcher(i);
            }
        }
        let mut keep: Vec<usize> = Vec::new();
        let mut results = Vec::new();
        let mut entry_funcs = Vec::new();
        for root in roots {
            match root.and_then(|f| self.reached(f).map(|all| (f, all))) {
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
            types: self.types,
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

    /// A function that creates `main`'s capabilities, calls it, and turns its
    /// result into the exit status.
    fn main(&mut self, def: &DefId) -> R<usize> {
        let Some(Item::Fn { module, sig }) = self.env.items.get(def) else {
            return Err(self.unsupported(0, Span::new(0, 0), "a program without `main`"));
        };
        let (module, sig) = (*module, *sig);
        let main = self.function(def, None, &Subst::new())?;
        let mut cx = Cx::new(module);
        let result = cx.local(Ty::Unit);
        let mut args = Vec::new();
        for p in &sig.params {
            if let Param::Named { ty, .. } = p {
                let t = self.declared(module, ty)?;
                let l = cx.hold(t, Operand::Null);
                args.push(Operand::Local(l));
            }
        }
        let ret = match &sig.ret {
            Some(t) => self.declared(module, t)?,
            None => Ty::Unit,
        };
        let site = self.site(module, sig.name.span);
        cx.callees.insert(main);
        let r = cx.set(
            ret,
            Rvalue::Call {
                func: main,
                args,
                site,
                back: Vec::new(),
            },
        );
        let checked_ret = sig.ret.as_ref().map(|t| self.env.lower(module, t));
        match (checked_ret, ret) {
            (Some(t), Ty::Obj(ty)) if t.is(ENV_EXIT) => {
                let code = cx.set(
                    Ty::Int,
                    Rvalue::Field {
                        obj: r,
                        ty,
                        variant: 0,
                        index: 0,
                    },
                );
                cx.emit(Stmt::Set(
                    result,
                    Rvalue::Runtime {
                        op: RtOp::Exit,
                        args: vec![code],
                    },
                ));
            }
            (Some(CheckedTy::Named(d, _)), Ty::Obj(ty)) if d.0 == checked::RESULT => {
                let err_ty = self.field_ty(ty, 1, 0);
                let tag = cx.set(Ty::Int, Rvalue::Tag(r.clone()));
                let site = self.site(module, sig.name.span);
                let is_err = cx.set(
                    Ty::Bool,
                    Rvalue::Binary {
                        op: Op::Eq,
                        ty: Ty::Int,
                        lhs: tag,
                        rhs: Operand::Int(1),
                        site,
                    },
                );
                let (report, ()) = cx.nested(|cx| {
                    let e = cx.set(
                        err_ty,
                        Rvalue::Field {
                            obj: r,
                            ty,
                            variant: 1,
                            index: 0,
                        },
                    );
                    cx.emit(Stmt::Set(
                        result,
                        Rvalue::Runtime {
                            op: RtOp::MainError(err_ty),
                            args: vec![e],
                        },
                    ));
                    Ok(())
                })?;
                cx.emit(Stmt::If {
                    cond: is_err,
                    then: report,
                    els: Vec::new(),
                });
            }
            _ => {}
        }
        cx.emit(Stmt::Return(Operand::Unit));
        let body = cx.take();
        self.push(
            Func {
                name: "main entry".to_string(),
                params: Vec::new(),
                locals: cx.locals,
                ret: Ty::Unit,
                body,
                result,
                post: Vec::new(),
                outs: Vec::new(),
            },
            cx.callees,
        )
    }

    /// A test; its capabilities are the runtime's fakes (`-DWRIT_TESTS`).
    fn test(&mut self, module: usize, decl: &'a TestDecl) -> R<usize> {
        let mut cx = Cx::new(module);
        let result = cx.local(Ty::Unit);
        for p in &decl.params {
            if let Param::Named { name, ty, .. } = p {
                let t = self.declared(module, ty)?;
                let l = cx.hold(t, Operand::Null);
                cx.names
                    .insert((module, format!("local:{}", name.span.lo)), l);
            }
        }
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
                outs: Vec::new(),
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

    fn ir_ty(&mut self, module: usize, span: Span, ty: &CheckedTy) -> R<Ty> {
        if let CheckedTy::Fn(params, ret) = ty {
            let key = format!("{ty:?}");
            if let Some(id) = self.type_ids.get(&key) {
                return Ok(Ty::Obj(*id));
            }
            let mut ps = Vec::new();
            for p in params {
                ps.push(self.ir_ty(module, span, p)?);
            }
            let ret = self.ir_ty(module, span, ret)?;
            return Ok(Ty::Obj(self.intern(key, ObjType::Fn { params: ps, ret })));
        }
        let CheckedTy::Named(def, args) = ty else {
            let what = match ty {
                CheckedTy::Param(..) => "generic code".to_string(),
                _ => format!("values of type `{ty}`"),
            };
            return Err(self.unsupported(module, span, &what));
        };
        match def.0.as_str() {
            checked::INT => return Ok(Ty::Int),
            checked::FLOAT => return Ok(Ty::Float),
            checked::BOOL => return Ok(Ty::Bool),
            checked::UNIT => return Ok(Ty::Unit),
            checked::STRING => return Ok(Ty::Str),
            _ => {}
        }
        let key = format!("{ty:?}");
        if let Some(id) = self.type_ids.get(&key) {
            return Ok(Ty::Obj(*id));
        }
        let capability = DefId(CAPABILITY.to_string());
        if self.env.implements(def, &capability) {
            if ![
                CONSOLE, ENV, CLOCK, RANDOM, FS, FS_READ, NET, DB_READ, DB_WRITE, LOG, LISTEN,
                PROCESS, SQL, SQL_DB, SQL_READ,
            ]
            .contains(&def.0.as_str())
            {
                let what = format!("the `{}` capability", short(&def.0));
                return Err(self.unsupported(module, span, &what));
            }
            return Ok(Ty::Obj(
                self.intern(key, ObjType::Cap { id: def.0.clone() }),
            ));
        }
        if def.0 == checked::LIST {
            let item_checked = args.first().cloned().unwrap_or(CheckedTy::Error);
            let item = self.ir_ty(module, span, &item_checked)?;
            return Ok(Ty::Obj(self.intern(key, ObjType::List { item })));
        }
        if def.0 == BYTES {
            return Ok(Ty::Obj(self.intern(key, ObjType::Bytes)));
        }
        if def.0 == SET {
            let item = self.ir_ty(
                module,
                span,
                &args.first().cloned().unwrap_or(CheckedTy::Error),
            )?;
            return Ok(Ty::Obj(self.intern(key, ObjType::Set { item })));
        }
        if def.0 == MAP {
            let arg = |i: usize| args.get(i).cloned().unwrap_or(CheckedTy::Error);
            let k = self.ir_ty(module, span, &arg(0))?;
            let v = self.ir_ty(module, span, &arg(1))?;
            return Ok(Ty::Obj(self.intern(key, ObjType::Map { key: k, value: v })));
        }
        if let Some(Item::Interface { .. }) = self.env.items.get(def) {
            for imp in self
                .env
                .impls
                .iter()
                .filter(|i| i.iface.as_ref() == Some(def))
            {
                let heap = imp.target.as_ref().is_some_and(|t| {
                    matches!(
                        self.env.items.get(t),
                        Some(Item::Record { .. } | Item::Enum { .. })
                    ) || [checked::INT, checked::FLOAT, checked::BOOL, checked::STRING]
                        .contains(&t.0.as_str())
                });
                if !heap {
                    let by = imp.target.as_ref().map_or("?", |t| short(&t.0));
                    let what = format!("an interface implemented by `{by}`");
                    return Err(self.unsupported(module, span, &what));
                }
            }
            return Ok(Ty::Obj(
                self.intern(key, ObjType::Iface { id: def.0.clone() }),
            ));
        }
        let (record, name, decl_module) = match self.env.items.get(def) {
            Some(Item::Record { module, decl }) => (true, decl.name.name.clone(), *module),
            Some(Item::Enum { module, decl }) => (false, decl.name.name.clone(), *module),
            _ => {
                let what = format!("values of type `{}`", short(&def.0));
                return Err(self.unsupported(module, span, &what));
            }
        };
        // A placeholder first, so recursive types find themselves.
        let id = self.intern(
            key,
            ObjType::Data {
                name: name.clone(),
                def: def.0.clone(),
                record,
                variants: Vec::new(),
            },
        );
        let map = self.env.subst_for(def, args);
        self.data_substs.insert(id, map.clone());
        let mut variants = Vec::new();
        for (vname, fields) in self.declared_variants(def) {
            let mut out = Vec::new();
            for (fname, fty) in fields {
                let t = self.env.lower(decl_module, fty).subst(&map);
                out.push((fname, self.ir_ty(module, span, &t)?));
            }
            variants.push(Variant {
                name: vname,
                fields: out,
            });
        }
        self.types[id] = ObjType::Data {
            name,
            def: def.0.clone(),
            record,
            variants,
        };
        Ok(Ty::Obj(id))
    }

    /// The type interned under `key`, interning `t` the first time.
    fn interned(&mut self, key: String, t: ObjType) -> usize {
        match self.type_ids.get(&key) {
            Some(&id) => id,
            None => self.intern(key, t),
        }
    }

    fn intern(&mut self, key: String, t: ObjType) -> usize {
        // One id per collection type, however it was reached: equality
        // compares descriptors.
        let structural = matches!(
            t,
            ObjType::List { .. } | ObjType::Set { .. } | ObjType::Map { .. } | ObjType::Bytes
        );
        if structural && let Some(id) = self.types.iter().position(|x| *x == t) {
            self.type_ids.insert(key, id);
            return id;
        }
        self.types.push(t);
        let id = self.types.len() - 1;
        self.type_ids.insert(key, id);
        id
    }

    /// The variants of a record (one, named after it) or an enum, with their
    /// declared fields; a positional payload is field `0`.
    fn declared_variants(&self, def: &DefId) -> Vec<(String, Vec<(String, &'a Type)>)> {
        let named = |fields: &'a [FieldDecl]| {
            fields
                .iter()
                .map(|f| (f.name.name.clone(), &f.ty))
                .collect::<Vec<_>>()
        };
        match self.env.items.get(def) {
            Some(Item::Record { decl, .. }) => vec![(decl.name.name.clone(), named(&decl.fields))],
            Some(Item::Enum { decl, .. }) => decl
                .variants
                .iter()
                .map(|v| {
                    let fields = match &v.payload {
                        VariantPayload::Unit => Vec::new(),
                        VariantPayload::Positional(t) => vec![("0".to_string(), t)],
                        VariantPayload::Fields(fs) => named(fs),
                    };
                    (v.name.name.clone(), fields)
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    fn checked_of(&self, cx: &Cx, e: &Expr) -> Option<CheckedTy> {
        let t = self.env.modules[cx.module].types.get(&e.span)?;
        Some(if cx.subst.is_empty() {
            t.clone()
        } else {
            t.subst(&cx.subst)
        })
    }

    fn ty_of(&mut self, cx: &Cx, e: &Expr) -> R<Ty> {
        match self.checked_of(cx, e) {
            Some(t) => self.ir_ty(cx.module, e.span, &t),
            None => Err(self.unsupported(cx.module, e.span, "an expression without a known type")),
        }
    }

    fn declared(&mut self, module: usize, t: &Type) -> R<Ty> {
        self.declared_in(module, t, &Subst::new())
    }

    /// A declared type, with the generic parameters of an instantiation.
    fn declared_in(&mut self, module: usize, t: &Type, subst: &Subst) -> R<Ty> {
        let lowered = self.env.lower(module, t).subst(subst);
        self.ir_ty(module, t.span, &lowered)
    }

    fn data(&self, ty: usize) -> &[Variant] {
        match &self.types[ty] {
            ObjType::Data { variants, .. } => variants,
            _ => &[],
        }
    }

    fn field_ty(&self, ty: usize, variant: usize, index: usize) -> Ty {
        self.types[ty].field(variant, index).unwrap_or(Ty::Unit)
    }

    fn field_index(&self, ty: usize, name: &str) -> Option<usize> {
        self.data(ty)
            .first()
            .and_then(|v| v.fields.iter().position(|(n, _)| *n == name))
    }

    fn variant_index(&self, ty: usize, name: &str) -> Option<usize> {
        self.data(ty).iter().position(|v| v.name == name)
    }

    fn list_item(&self, ty: Ty) -> Option<Ty> {
        match ty {
            Ty::Obj(t) => match &self.types[t] {
                ObjType::List { item } => Some(*item),
                _ => None,
            },
            _ => None,
        }
    }

    // ------------------------------------------------------------ functions

    /// The function `def`, lowered once per instantiation. `site` is where it
    /// is called from.
    fn function(&mut self, def: &DefId, site: Option<(usize, Span)>, subst: &Subst) -> R<usize> {
        let key = if subst.is_empty() {
            def.0.clone()
        } else {
            format!("{}{}", def.0, subst_key(subst))
        };
        if let Some(&i) = self.by_key.get(&key) {
            return Ok(i);
        }
        let Some(Item::Fn { module, sig }) = self.env.items.get(def) else {
            let (m, span) = site.unwrap_or((0, Span::new(0, 0)));
            return Err(self.unsupported(m, span, "a call of something other than a function"));
        };
        let (module, sig) = (*module, *sig);
        let Some(body) = self.body_of(module, sig) else {
            let (m, span) = site.unwrap_or((module, sig.name.span));
            let what = format!("the built-in function `{}`", sig.name.name);
            return Err(self.unsupported(m, span, &what));
        };
        Ok(self.lower_fn(key, module, sig, body, None, subst.clone()))
    }

    /// Lowers a function body once per key; failures are kept for `reached`.
    fn lower_fn(
        &mut self,
        key: String,
        module: usize,
        sig: &'a FnSig,
        body: &'a Block,
        self_ty: Option<Ty>,
        subst: Subst,
    ) -> usize {
        if let Some(&i) = self.by_key.get(&key) {
            return i;
        }
        let index = self.funcs.len();
        self.funcs.push(None);
        self.calls.push(HashSet::new());
        self.by_key.insert(key, index);
        match self.fn_decl(module, sig, body, self_ty, subst) {
            Ok((func, callees)) => {
                self.funcs[index] = Some(func);
                self.calls[index] = callees;
            }
            Err(u) => {
                self.failed.insert(index, u);
            }
        }
        index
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

    fn fn_decl(
        &mut self,
        module: usize,
        sig: &'a FnSig,
        body: &'a Block,
        self_ty: Option<Ty>,
        subst: Subst,
    ) -> R<(Func, HashSet<usize>)> {
        let name = &sig.name;
        let mut cx = Cx::new(module);
        cx.subst = subst;
        let mut params = Vec::new();
        let mut outs = Vec::new();
        // A function used as a value takes its (empty) closure first, as a
        // lambda does; `self_ty` is then that closure's type.
        if let Some(t) = self_ty
            && !sig.params.iter().any(Param::is_self)
        {
            params.push(cx.local(t));
        }
        for p in &sig.params {
            match p {
                Param::Named {
                    name: pname,
                    ty,
                    mutable,
                } => {
                    let l = cx.local(self.declared_in(module, ty, &cx.subst)?);
                    cx.names
                        .insert((module, format!("local:{}", pname.span.lo)), l);
                    params.push(l);
                    if *mutable {
                        outs.push(l);
                    }
                }
                Param::SelfParam(s) | Param::VarSelf(s) => {
                    let t = self_ty.ok_or_else(|| self.unsupported(module, *s, "a method"))?;
                    let l = cx.local(t);
                    cx.names.insert((module, format!("local:{}", s.lo)), l);
                    params.push(l);
                    if matches!(p, Param::VarSelf(_)) {
                        outs.push(l);
                    }
                }
            }
        }
        let ret = match &sig.ret {
            Some(t) => self.declared_in(module, t, &cx.subst)?,
            None => Ty::Unit,
        };
        cx.ret = ret;
        let result = cx.local(ret);
        if std::mem::take(&mut self.prologue) {
            self.prologue_checks(&mut cx, module, sig, &params)?;
        }
        if let Some(d) = &sig.decreases {
            let v = self.expr(&mut cx, d)?;
            let l = cx.hold(Ty::Int, v);
            if !self.proved(module, d.span) {
                let site = self.site(module, d.span);
                let v = Operand::Local(l);
                let ok = self.compare(
                    &mut cx,
                    Op::Ge,
                    Ty::Int,
                    v.clone(),
                    Operand::Int(0),
                    site.clone(),
                )?;
                let message = vec![
                    Part::Text(format!(
                        "the measure `{}` of `{}` is negative: ",
                        self.src(module, d.span),
                        name.name
                    )),
                    Part::Value(v, Ty::Int),
                ];
                self.check(&mut cx, ok, message, site);
            }
            cx.this = Some((sig as *const FnSig, l));
        }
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
                let l = cx.hold(ty, v);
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
            let subject = Operand::Local(result);
            self.refinement(&mut cx, module, t, subject, ret, "the result", None)?;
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
            outs,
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
                self.refinement(cx, module, base, subject.clone(), ty, what, blame)?;
                let saved = std::mem::replace(&mut cx.module, module);
                let ok = self.holds(cx, refinement, subject.clone(), ty);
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
                if let TypeKind::Named { args, .. } = &t.kind
                    && args.iter().any(|a| self.deep_refined(module, a))
                {
                    self.argument_refinements(cx, module, args, subject, ty, what, blame)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// True when `t` or one of its type arguments carries a refinement.
    fn deep_refined(&self, module: usize, t: &Type) -> bool {
        match &t.kind {
            TypeKind::Named { args, .. } => {
                self.refined(module, t) || args.iter().any(|a| self.deep_refined(module, a))
            }
            _ => self.refined(module, t),
        }
    }

    /// The refinements of type arguments, on the parts of `subject` they
    /// type: list and set items, map keys and values (entry by entry), and
    /// fields of a record or variant declared as a bare type parameter.
    #[allow(clippy::too_many_arguments)]
    fn argument_refinements(
        &mut self,
        cx: &mut Cx,
        module: usize,
        args: &'a [Type],
        subject: Operand,
        ty: Ty,
        what: &str,
        blame: Option<(usize, Span)>,
    ) -> R<()> {
        let Ty::Obj(t) = ty else {
            return Ok(());
        };
        let site = self.site(module, args[0].span);
        match self.types[t].clone() {
            ObjType::List { item } => self.each(cx, subject, item, &site, |this, cx, x| {
                this.refinement(cx, module, &args[0], x, item, what, blame)
            }),
            ObjType::Set { item } => {
                let list_ty = self.list_of(item);
                let items = cx.set(
                    Ty::Obj(list_ty),
                    Rvalue::Runtime {
                        op: RtOp::MapColumn(0, list_ty),
                        args: vec![subject],
                    },
                );
                self.each(cx, items, item, &site, |this, cx, x| {
                    this.refinement(cx, module, &args[0], x, item, what, blame)
                })
            }
            ObjType::Map { key, value } if args.len() == 2 => {
                let (kl, vl) = (self.list_of(key), self.list_of(value));
                let column = |which: i64, l: usize| Rvalue::Runtime {
                    op: RtOp::MapColumn(which, l),
                    args: vec![subject.clone()],
                };
                let keys = cx.set(Ty::Obj(kl), column(0, kl));
                let values = cx.set(Ty::Obj(vl), column(1, vl));
                let i = cx.hold(Ty::Int, Operand::Int(0));
                self.each(cx, keys, key, &site, |this, cx, k| {
                    this.refinement(cx, module, &args[0], k, key, what, blame)?;
                    let v = cx.set(
                        value,
                        Rvalue::Runtime {
                            op: RtOp::ListAt,
                            args: vec![values.clone(), Operand::Local(i)],
                        },
                    );
                    this.refinement(cx, module, &args[1], v, value, what, blame)?;
                    cx.emit(Stmt::Set(
                        i,
                        Rvalue::Binary {
                            op: Op::Add,
                            ty: Ty::Int,
                            lhs: Operand::Local(i),
                            rhs: Operand::Int(1),
                            site: site.clone(),
                        },
                    ));
                    Ok(())
                })
            }
            ObjType::Data { def, record, .. } => {
                let owner = DefId(def);
                let params = self.env.type_params(&owner);
                for (v, (_, fields)) in self.declared_variants(&owner).into_iter().enumerate() {
                    let decl_module = match self.env.items.get(&owner) {
                        Some(Item::Record { module, .. } | Item::Enum { module, .. }) => *module,
                        _ => module,
                    };
                    let checks: Vec<(usize, &'a Type)> = fields
                        .iter()
                        .enumerate()
                        .filter_map(|(i, (_, fty))| {
                            let declared = self.env.lower(decl_module, fty);
                            let at = params.iter().position(|p| *p == declared)?;
                            args.get(at).map(|a| (i, a))
                        })
                        .collect();
                    if checks.is_empty() {
                        continue;
                    }
                    let (then, ()) = cx.nested(|cx| {
                        for (i, arg) in checks {
                            let fty = self.field_ty(t, v, i);
                            let f = cx.set(
                                fty,
                                Rvalue::Field {
                                    obj: subject.clone(),
                                    ty: t,
                                    variant: v,
                                    index: i,
                                },
                            );
                            self.refinement(cx, module, arg, f, fty, what, blame)?;
                        }
                        Ok(())
                    })?;
                    let is = if record {
                        Operand::Bool(true)
                    } else {
                        let tag = cx.set(Ty::Int, Rvalue::Tag(subject.clone()));
                        cx.set(
                            Ty::Bool,
                            Rvalue::Binary {
                                op: Op::Eq,
                                ty: Ty::Int,
                                lhs: tag,
                                rhs: Operand::Int(v as i128),
                                site: site.clone(),
                            },
                        )
                    };
                    cx.emit(Stmt::If {
                        cond: is,
                        then,
                        els: Vec::new(),
                    });
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The `List<item>` type.
    fn list_of(&mut self, item: Ty) -> usize {
        let key = format!("list of {item:?}");
        match self.type_ids.get(&key) {
            Some(t) => *t,
            None => self.intern(key, ObjType::List { item }),
        }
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
                    self.ordered(cx, subject.clone(), r.span)?;
                    self.ordered(cx, other.clone(), r.span)?;
                }
                let site = self.site(m, r.span);
                self.compare(cx, op, ty, subject, other, site)
            }
            RefinementKind::Range { lo, hi } => {
                let lo = self.expr(cx, lo)?;
                let hi = self.expr(cx, hi)?;
                let site = self.site(m, r.span);
                let above = self.compare(cx, Op::Ge, ty, subject.clone(), lo, site.clone())?;
                let below = self.compare(cx, Op::Lt, ty, subject, hi, site)?;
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
                let mut values = vec![(first, subject, ty)];
                for a in args {
                    let v = self.expr(cx, &a.value)?;
                    let t = self.ty_of(cx, &a.value)?;
                    values.push((a.label.as_ref().map(|l| l.name.clone()), v, t));
                }
                self.call_fn(cx, &def, (values, &[]), r.span, Ty::Bool, Subst::new())
            }
            RefinementKind::Not(inner) => {
                let v = self.holds(cx, inner, subject, ty)?;
                Ok(cx.set(Ty::Bool, Rvalue::Not(v)))
            }
            RefinementKind::All(items) | RefinementKind::Any(items) => {
                let all = matches!(r.kind, RefinementKind::All(_));
                let res = cx.hold(Ty::Bool, Operand::Bool(all));
                for item in items {
                    let (mut stmts, v) =
                        cx.nested(|cx| self.holds(cx, item, subject.clone(), ty))?;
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

    /// A comparison of two values of type `ty`.
    fn compare(
        &mut self,
        cx: &mut Cx,
        op: Op,
        ty: Ty,
        lhs: Operand,
        rhs: Operand,
        site: Site,
    ) -> R<Operand> {
        let ordered = matches!(ty, Ty::Int | Ty::Float | Ty::Str);
        if !ordered && !matches!(op, Op::Eq | Op::Ne) {
            return Err(self.unsupported(site.module, site.span, "ordering these values"));
        }
        if ty == Ty::Unit {
            return Ok(Operand::Bool(op == Op::Eq));
        }
        Ok(cx.set(
            Ty::Bool,
            Rvalue::Binary {
                op,
                ty,
                lhs,
                rhs,
                site,
            },
        ))
    }

    /// Fails with "cannot compare" if `x` is NaN.
    fn ordered(&mut self, cx: &mut Cx, x: Operand, span: Span) -> R<()> {
        let site = self.site(cx.module, span);
        let ok = cx.set(
            Ty::Bool,
            Rvalue::Binary {
                op: Op::Eq,
                ty: Ty::Float,
                lhs: x.clone(),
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
            _ => return Err(self.unsupported(m, span, "this operator")),
        })
    }

    // ------------------------------------------------------------ records

    /// True when `t` carries a refinement, directly or through an alias.
    fn refined(&self, module: usize, t: &Type) -> bool {
        match &t.kind {
            TypeKind::Refined { .. } => true,
            TypeKind::Named { path, .. } => {
                let def = path
                    .iter()
                    .rev()
                    .find_map(|i| self.env.def_at(module, i.span));
                match def.and_then(|d| self.env.items.get(d)) {
                    Some(Item::Alias { module, decl }) => self.refined(*module, &decl.ty),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// The refinements of a record's fields, as the interpreter checks them
    /// when the record is built or changed with `with`.
    fn field_refinements(&mut self, cx: &mut Cx, obj: Operand, ty: usize, def: &DefId) -> R<()> {
        let Some(Item::Record { module, decl }) = self.env.items.get(def) else {
            return Ok(());
        };
        let (module, decl) = (*module, *decl);
        let subst = self.data_substs.get(&ty).cloned().unwrap_or_default();
        let saved_subst = std::mem::replace(&mut cx.subst, subst);
        let outcome = self.refined_fields(cx, obj, ty, module, decl);
        cx.subst = saved_subst;
        outcome
    }

    fn refined_fields(
        &mut self,
        cx: &mut Cx,
        obj: Operand,
        ty: usize,
        module: usize,
        decl: &'a RecordDecl,
    ) -> R<()> {
        for (i, fd) in decl.fields.iter().enumerate() {
            if !self.refined(module, &fd.ty) {
                continue;
            }
            let fty = self.field_ty(ty, 0, i);
            let f = cx.set(
                fty,
                Rvalue::Field {
                    obj: obj.clone(),
                    ty,
                    variant: 0,
                    index: i,
                },
            );
            let what = format!("field `{}` of `{}`", fd.name.name, decl.name.name);
            self.refinement(cx, module, &fd.ty, f, fty, &what, None)?;
        }
        Ok(())
    }

    fn invariants(&mut self, cx: &mut Cx, obj: Operand, ty: Ty, def: &DefId) -> R<()> {
        let Some(Item::Record { module, decl }) = self.env.items.get(def) else {
            return Ok(());
        };
        let (module, decl) = (*module, *decl);
        if decl.invariants.is_empty() {
            return Ok(());
        }
        let saved_module = std::mem::replace(&mut cx.module, module);
        let saved_self = cx.self_value.replace(obj.clone());
        let subst = match ty {
            Ty::Obj(t) => self.data_substs.get(&t).cloned().unwrap_or_default(),
            _ => Subst::new(),
        };
        let saved_subst = std::mem::replace(&mut cx.subst, subst);
        let mut outcome = Ok(());
        for inv in &decl.invariants {
            let ok = match self.expr(cx, inv) {
                Ok(ok) => ok,
                Err(u) => {
                    outcome = Err(u);
                    break;
                }
            };
            let message = vec![
                Part::Text(format!(
                    "invariant of `{}` violated: `{}` is false for ",
                    decl.name.name,
                    self.src(module, inv.span)
                )),
                Part::Value(obj.clone(), ty),
            ];
            let site = self.site(module, inv.span);
            self.check(cx, ok, message, site);
        }
        cx.module = saved_module;
        cx.self_value = saved_self;
        cx.subst = saved_subst;
        outcome
    }

    /// The record or variant a constructor names, its type and variant.
    fn ctor(&mut self, cx: &Cx, ctor: &Expr, e: &Expr) -> R<(DefId, usize, usize)> {
        let m = cx.module;
        let span = match &ctor.kind {
            ExprKind::Field { name, .. } => name.span,
            _ => ctor.span,
        };
        let Some(def) = self.env.def_at(m, span).cloned() else {
            return Err(self.unsupported(m, e.span, "an unknown constructor"));
        };
        let Ty::Obj(ty) = self.ty_of(cx, e)? else {
            return Err(self.unsupported(m, e.span, "this constructor"));
        };
        let variant = match self.env.items.get(&def) {
            Some(Item::Variant { index, .. }) => *index,
            _ => 0,
        };
        Ok((def, ty, variant))
    }

    /// A copy of record `obj` with field `index` set to `v`.
    fn replace_field(
        &mut self,
        cx: &mut Cx,
        obj: Operand,
        ty: usize,
        index: usize,
        v: Operand,
    ) -> Operand {
        cx.set(
            Ty::Obj(ty),
            Rvalue::Update {
                obj,
                ty,
                index,
                value: v,
            },
        )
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
                // A declared type may be wider than the value's (an interface).
                let vt = match ty {
                    Some(t) => match self.declared_in(m, t, &cx.subst.clone()) {
                        Ok(t) => t,
                        Err(_) => self.ty_of(cx, value)?,
                    },
                    None => self.ty_of(cx, value)?,
                };
                if let Some(t) = ty {
                    self.refinement(cx, m, t, v.clone(), vt, &name.name, None)?;
                }
                let l = cx.hold(vt, v);
                cx.names.insert((m, format!("local:{}", name.span.lo)), l);
            }
            StmtKind::Assign { target, value } => {
                if self.push_in_place(cx, target, value)?
                    || self.with_in_place(cx, target, value)?
                {
                    return Ok(());
                }
                cx.consume = self.receiver_of(cx, target, value);
                let v = self.expr(cx, value);
                cx.consume = None;
                let v = v?;
                self.assign(cx, target, v)?;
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
                decreases,
                body,
            } => {
                self.loop_invariants(cx, invariants, "on entry")?;
                let previous = cx.hold(Ty::Int, Operand::Int(0));
                let first = cx.hold(Ty::Bool, Operand::Bool(true));
                let (body, ()) = cx.nested(|cx| {
                    let c = self.expr(cx, cond)?;
                    cx.emit(Stmt::If {
                        cond: c,
                        then: Vec::new(),
                        els: vec![Stmt::Break],
                    });
                    if let Some(d) = decreases {
                        self.loop_measure(cx, d, previous, first)?;
                    }
                    self.block(cx, body).map(|_| ())
                })?;
                let (step, ()) =
                    cx.nested(|cx| self.loop_invariants(cx, invariants, "after an iteration"))?;
                cx.emit(Stmt::Loop { body, step });
            }
            StmtKind::For {
                var,
                iter,
                invariants,
                body,
            } => self.for_loop(cx, var.as_ref(), iter, invariants, body)?,
            StmtKind::Assert(e) => {
                let site = self.site(m, e.span);
                if let ExprKind::Binary { op, lhs, rhs } = &e.kind
                    && matches!(
                        op,
                        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
                    )
                {
                    let (lt, rt) = (self.ty_of(cx, lhs)?, self.ty_of(cx, rhs)?);
                    let a = self.expr(cx, lhs)?;
                    let a = Operand::Local(cx.hold(lt, a));
                    let b = self.expr(cx, rhs)?;
                    let b = Operand::Local(cx.hold(rt, b));
                    let cmp = self.comparison(m, *op, e.span)?;
                    let ok = self.compare(cx, cmp, lt, a.clone(), b.clone(), site.clone())?;
                    let quote = |t: Ty| if t == Ty::Str { "\"" } else { "" };
                    let message = vec![
                        Part::Text(format!(
                            "assertion failed: {} (left: {}",
                            self.src(m, e.span),
                            quote(lt)
                        )),
                        Part::Value(a, lt),
                        Part::Text(format!("{}, right: {}", quote(lt), quote(rt))),
                        Part::Value(b, rt),
                        Part::Text(format!("{})", quote(rt))),
                    ];
                    self.check(cx, ok, message, site);
                } else {
                    let ok = self.expr(cx, e)?;
                    let message = vec![Part::Text(format!(
                        "assertion failed: {}",
                        self.src(m, e.span)
                    ))];
                    self.check(cx, ok, message, site);
                }
            }
            StmtKind::Note(_) => {}
            StmtKind::Expr(e) => {
                self.expr(cx, e)?;
            }
        }
        Ok(())
    }

    /// `xs = xs.push(item)`, compiled so that the list can grow in place
    /// when nothing else holds it. False when the statement is not one.
    fn push_in_place(&mut self, cx: &mut Cx, target: &'a Expr, value: &'a Expr) -> R<bool> {
        let m = cx.module;
        let ExprKind::Call { callee, args } = &value.kind else {
            return Ok(false);
        };
        let ExprKind::Field { base, name } = &callee.kind else {
            return Ok(false);
        };
        // The collection is a variable, or a field of one (`x.f = x.f.push(v)`).
        let place = |e: &Expr| -> Option<(Option<DefId>, Option<String>)> {
            match &e.kind {
                ExprKind::Name(_) => Some((self.env.def_at(m, e.span).cloned(), None)),
                ExprKind::Field { base: b, name: f }
                    if matches!(b.kind, ExprKind::Name(_) | ExprKind::SelfRef) =>
                {
                    Some((self.env.def_at(m, b.span).cloned(), Some(f.name.clone())))
                }
                _ => None,
            }
        };
        let (Some(t), Some(r)) = (place(target), place(base)) else {
            return Ok(false);
        };
        let same = t.0.is_some() && t == r;
        let (owner, targs) = match self.checked_of(cx, base) {
            Some(CheckedTy::Named(d, targs)) => (d, targs),
            _ => return Ok(false),
        };
        let op = match (owner.0.as_str(), name.name.as_str()) {
            (checked::LIST, "push") => RtOp::ListPush,
            (checked::LIST, "set") => RtOp::ListSet,
            (checked::LIST, "remove_last") => RtOp::ListRemoveLast,
            (MAP, "insert") => RtOp::MapInsert,
            (SET, "insert") => RtOp::SetInsert,
            _ => return Ok(false),
        };
        let Some(method) = self.find_method(&owner, &name.name) else {
            return Ok(false);
        };
        if !same {
            return Ok(false);
        }
        let field = match (&target.kind, &t.1) {
            (ExprKind::Field { base: record, .. }, Some(f)) => {
                let rt = self.ty_of(cx, record)?;
                let (Ty::Obj(ty), Some(def)) = (rt, self.checked_of(cx, record)) else {
                    return Ok(false);
                };
                let Some(index) = self.field_index(ty, f) else {
                    return Ok(false);
                };
                Some((self.place(cx, record.span)?, ty, index, rt, def))
            }
            _ => None,
        };
        let values = self.args(cx, args)?;
        let l = match &field {
            Some((record, ty, index, _, _)) => {
                let ct = self.field_ty(*ty, 0, *index);
                let taken = Rvalue::Take {
                    obj: Operand::Local(*record),
                    ty: *ty,
                    index: *index,
                };
                match cx.set(ct, taken) {
                    Operand::Local(c) => c,
                    _ => return Ok(false),
                }
            }
            None => self.place(cx, target.span)?,
        };
        let subst: Subst = method.generics.iter().cloned().zip(targs).collect();
        let bound = self.checks(
            cx,
            method.module,
            method.sig,
            Some(l),
            values,
            value.span,
            subst,
        )?;
        let mut all = vec![Operand::Local(l)];
        all.extend(bound.into_iter().map(Operand::Local));
        cx.emit(Stmt::Set(l, Rvalue::Runtime { op, args: all }));
        if let Some((record, ty, index, rt, def)) = field {
            let update = Rvalue::Update {
                obj: Operand::Local(record),
                ty,
                index,
                value: Operand::Local(l),
            };
            cx.emit(Stmt::Set(record, update));
            if let CheckedTy::Named(def, _) = def {
                self.invariants(cx, Operand::Local(record), rt, &def)?;
            }
        }
        Ok(true)
    }

    /// `x` in `x = x.m(..)`, when `x` is a heap variable: the method can then
    /// own the only reference and update it in place.
    fn receiver_of(&self, cx: &Cx, target: &Expr, value: &Expr) -> Option<(Span, Local)> {
        let m = cx.module;
        let ExprKind::Call { callee, .. } = &value.kind else {
            return None;
        };
        let ExprKind::Field { base, .. } = &callee.kind else {
            return None;
        };
        let (ExprKind::Name(_), ExprKind::Name(_)) = (&target.kind, &base.kind) else {
            return None;
        };
        let def = self.env.def_at(m, target.span)?;
        if self.env.def_at(m, base.span) != Some(def) {
            return None;
        }
        let l = *cx.names.get(&(m, def.0.clone()))?;
        cx.locals[l].is_heap().then_some((value.span, l))
    }

    /// `x = x with { .. }`: the values first, then each field set on `x`
    /// itself, in place when it is unique. False when the statement is not one.
    fn with_in_place(&mut self, cx: &mut Cx, target: &'a Expr, value: &'a Expr) -> R<bool> {
        let m = cx.module;
        let (ExprKind::Name(_), ExprKind::With { base, fields }) = (&target.kind, &value.kind)
        else {
            return Ok(false);
        };
        let same = matches!(base.kind, ExprKind::Name(_))
            && self.env.def_at(m, base.span).is_some()
            && self.env.def_at(m, base.span) == self.env.def_at(m, target.span);
        let bt = self.ty_of(cx, value)?;
        let (true, Ty::Obj(ty)) = (same, bt) else {
            return Ok(false);
        };
        let l = self.place(cx, target.span)?;
        let mut updates = Vec::new();
        for fi in fields {
            let x = self.expr(cx, &fi.value)?;
            let Some(index) = self.field_index(ty, &fi.name.name) else {
                return Err(self.unsupported(m, fi.name.span, "this field"));
            };
            let fty = self.field_ty(ty, 0, index);
            updates.push((index, Operand::Local(cx.hold(fty, x))));
        }
        for (index, x) in updates {
            let update = Rvalue::Update {
                obj: Operand::Local(l),
                ty,
                index,
                value: x,
            };
            cx.emit(Stmt::Set(l, update));
        }
        if let Some(CheckedTy::Named(def, _)) = self.checked_of(cx, value) {
            self.field_refinements(cx, Operand::Local(l), ty, &def)?;
            self.invariants(cx, Operand::Local(l), bt, &def)?;
        }
        Ok(true)
    }

    /// Writes `v` into a place: a variable or a field of one. Changing a field
    /// rebuilds the record and checks its invariants, as the interpreter does.
    fn assign(&mut self, cx: &mut Cx, target: &'a Expr, v: Operand) -> R<()> {
        let m = cx.module;
        match &target.kind {
            ExprKind::Name(_) | ExprKind::SelfRef => {
                let l = self.place(cx, target.span)?;
                cx.emit(Stmt::Set(l, Rvalue::Use(v)));
                Ok(())
            }
            ExprKind::Field { base, name } => {
                let bt = self.ty_of(cx, base)?;
                let Ty::Obj(ty) = bt else {
                    return Err(self.unsupported(m, target.span, "assigning here"));
                };
                let Some(index) = self.field_index(ty, &name.name) else {
                    return Err(self.unsupported(m, name.span, "this field"));
                };
                if matches!(base.kind, ExprKind::Name(_) | ExprKind::SelfRef) {
                    // `x.f = v` changes `x` itself, in place when it is unique.
                    let l = self.place(cx, base.span)?;
                    let update = Rvalue::Update {
                        obj: Operand::Local(l),
                        ty,
                        index,
                        value: v,
                    };
                    cx.emit(Stmt::Set(l, update));
                    if let Some(CheckedTy::Named(def, _)) = self.checked_of(cx, base) {
                        self.invariants(cx, Operand::Local(l), bt, &def)?;
                    }
                    return Ok(());
                }
                let current = self.expr(cx, base)?;
                let updated = self.replace_field(cx, current, ty, index, v);
                if let Some(CheckedTy::Named(def, _)) = self.checked_of(cx, base) {
                    self.invariants(cx, updated.clone(), bt, &def)?;
                }
                self.assign(cx, base, updated)
            }
            _ => Err(self.unsupported(m, target.span, "assigning here")),
        }
    }

    /// A `for` over `lo..hi` (in an invariant, the variable is the next
    /// position: D086) or over a list.
    fn for_loop(
        &mut self,
        cx: &mut Cx,
        var: Option<&Ident>,
        iter: &'a Expr,
        invariants: &'a [Expr],
        body: &'a Block,
    ) -> R<()> {
        let m = cx.module;
        let range = match &iter.kind {
            ExprKind::Binary {
                op: BinOp::Range,
                lhs,
                rhs,
            } => Some((lhs, rhs)),
            _ => None,
        };
        let site = self.site(m, iter.span);
        let (start, end, list, item_ty) = match range {
            Some((lhs, rhs)) => {
                let lo = self.expr(cx, lhs)?;
                let hi = self.expr(cx, rhs)?;
                (lo, hi, None, Ty::Int)
            }
            None => {
                let l = self.expr(cx, iter)?;
                let lt = self.ty_of(cx, iter)?;
                let Some(item) = self.list_item(lt) else {
                    return Err(self.unsupported(m, iter.span, "a `for` over this"));
                };
                let list = cx.hold(lt, l);
                let len = cx.set(
                    Ty::Int,
                    Rvalue::Runtime {
                        op: RtOp::ListLen,
                        args: vec![Operand::Local(list)],
                    },
                );
                (Operand::Int(0), len, Some(list), item)
            }
        };
        let i = cx.hold(Ty::Int, start);
        let end = cx.hold(Ty::Int, end);
        let item = var.map(|v| {
            let l = cx.local(item_ty);
            cx.names.insert((m, format!("local:{}", v.span.lo)), l);
            l
        });
        let bind = |cx: &mut Cx| {
            if let Some(l) = item {
                let rv = match list {
                    Some(list) => Rvalue::Runtime {
                        op: RtOp::ListAt,
                        args: vec![Operand::Local(list), Operand::Local(i)],
                    },
                    None => Rvalue::Use(Operand::Local(i)),
                };
                cx.emit(Stmt::Set(l, rv));
            }
        };
        if list.is_none() {
            bind(cx);
        }
        self.loop_invariants(cx, invariants, "on entry")?;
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
            if list.is_none() {
                bind(cx);
            }
            self.loop_invariants(cx, invariants, "after an iteration")
        })?;
        cx.emit(Stmt::Loop { body, step });
        Ok(())
    }

    /// A `while` measure, at the start of an iteration: at least 0, and below
    /// its value at the start of the previous one, as the interpreter checks.
    fn loop_measure(&mut self, cx: &mut Cx, d: &'a Expr, previous: Local, first: Local) -> R<()> {
        let m = cx.module;
        let v = self.expr(cx, d)?;
        let v = Operand::Local(cx.hold(Ty::Int, v));
        if !self.proved(m, d.span) {
            let text = self.src(m, d.span);
            let site = self.site(m, d.span);
            let ok = self.compare(
                cx,
                Op::Ge,
                Ty::Int,
                v.clone(),
                Operand::Int(0),
                site.clone(),
            )?;
            let message = vec![
                Part::Text(format!("loop measure `{text}` is negative: ")),
                Part::Value(v.clone(), Ty::Int),
            ];
            self.check(cx, ok, message, site.clone());
            let then = Vec::new();
            let (els, ()) = cx.nested(|cx| {
                let lower = self.compare(
                    cx,
                    Op::Lt,
                    Ty::Int,
                    v.clone(),
                    Operand::Local(previous),
                    site.clone(),
                )?;
                let message = vec![
                    Part::Text(format!("loop measure `{text}` does not decrease: it was ")),
                    Part::Value(Operand::Local(previous), Ty::Int),
                    Part::Text(", then ".to_string()),
                    Part::Value(v.clone(), Ty::Int),
                ];
                self.check(cx, lower, message, site.clone());
                Ok(())
            })?;
            cx.emit(Stmt::If {
                cond: Operand::Local(first),
                then,
                els,
            });
        }
        cx.emit(Stmt::Set(previous, Rvalue::Use(v)));
        cx.emit(Stmt::Set(first, Rvalue::Use(Operand::Bool(false))));
        Ok(())
    }

    fn loop_invariants(&mut self, cx: &mut Cx, invariants: &'a [Expr], when: &str) -> R<()> {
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

    /// The value of `e`, boxed when the checker accepted a primitive there
    /// as an interface value.
    fn expr(&mut self, cx: &mut Cx, e: &'a Expr) -> R<Operand> {
        let v = self.expr_inner(cx, e)?;
        let coerced = self.env.modules[cx.module].coercions.get(&e.span).cloned();
        match coerced {
            Some(CheckedTy::Named(def, _)) => {
                let (bx, _) = self.box_type(&def.0);
                Ok(cx.set(
                    Ty::Obj(bx),
                    Rvalue::New {
                        ty: bx,
                        variant: 0,
                        fields: vec![v],
                    },
                ))
            }
            _ => Ok(v),
        }
    }

    /// The box holding a primitive (`Int`, `Float`, `Bool`, `String`) as an
    /// interface value, and the primitive's type.
    fn box_type(&mut self, def: &str) -> (usize, Ty) {
        let inner = match def {
            checked::INT => Ty::Int,
            checked::FLOAT => Ty::Float,
            checked::BOOL => Ty::Bool,
            _ => Ty::Str,
        };
        let id = self.interned(
            format!("box {def}"),
            ObjType::Data {
                name: String::new(),
                def: def.to_string(),
                record: true,
                variants: vec![Variant {
                    name: String::new(),
                    fields: vec![("0".to_string(), inner)],
                }],
            },
        );
        (id, inner)
    }

    fn expr_inner(&mut self, cx: &mut Cx, e: &'a Expr) -> R<Operand> {
        let m = cx.module;
        match &e.kind {
            ExprKind::Lit(Lit::Int(t)) => match crate::interp::parse_int(t) {
                Some(n) => Ok(Operand::Int(n)),
                None => Err(self.unsupported(m, e.span, "an integer literal beyond 128 bits")),
            },
            ExprKind::Lit(Lit::Float(t)) => Ok(Operand::Float(
                t.replace('_', "").parse().unwrap_or(f64::NAN),
            )),
            ExprKind::Lit(Lit::Bool(b)) => Ok(Operand::Bool(*b)),
            ExprKind::Lit(Lit::Str(s)) => Ok(Operand::Str(s.clone())),
            ExprKind::Interpolated(parts) => self.interpolated(cx, parts),
            ExprKind::Name(_) => self.name(cx, e, e.span),
            ExprKind::Field { name, .. } if self.env.def_at(m, name.span).is_some() => {
                self.name(cx, e, name.span)
            }
            ExprKind::Field { base, name } => {
                let b = self.expr(cx, base)?;
                let Ty::Obj(ty) = self.ty_of(cx, base)? else {
                    return Err(self.unsupported(m, name.span, "this field"));
                };
                let Some(index) = self.field_index(ty, &name.name) else {
                    return Err(self.unsupported(m, name.span, "this field"));
                };
                let fty = self.field_ty(ty, 0, index);
                Ok(cx.set(
                    fty,
                    Rvalue::Field {
                        obj: b,
                        ty,
                        variant: 0,
                        index,
                    },
                ))
            }
            ExprKind::SelfRef => match self.env.def_at(m, e.span) {
                Some(d) if d.0.starts_with("local:") => self.place(cx, e.span).map(Operand::Local),
                _ => cx
                    .self_value
                    .clone()
                    .ok_or_else(|| self.unsupported(m, e.span, "`self` here")),
            },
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
            ExprKind::List(items) => {
                let lt = self.ty_of(cx, e)?;
                let Ty::Obj(t) = lt else {
                    return Err(self.unsupported(m, e.span, "this list"));
                };
                let list = cx.local(lt);
                cx.emit(Stmt::Set(
                    list,
                    Rvalue::Runtime {
                        op: RtOp::ListNew(t),
                        args: Vec::new(),
                    },
                ));
                for item in items {
                    let v = self.expr(cx, item)?;
                    cx.emit(Stmt::Set(
                        list,
                        Rvalue::Runtime {
                            op: RtOp::ListPush,
                            args: vec![Operand::Local(list), v],
                        },
                    ));
                }
                Ok(Operand::Local(list))
            }
            ExprKind::Record { ctor, fields } => self.record(cx, e, ctor, fields),
            ExprKind::With { base, fields } => {
                let mut v = self.expr(cx, base)?;
                let bt = self.ty_of(cx, e)?;
                let Ty::Obj(ty) = bt else {
                    return Err(self.unsupported(m, e.span, "`with` here"));
                };
                for fi in fields {
                    let x = self.expr(cx, &fi.value)?;
                    let Some(index) = self.field_index(ty, &fi.name.name) else {
                        return Err(self.unsupported(m, fi.name.span, "this field"));
                    };
                    v = self.replace_field(cx, v, ty, index, x);
                }
                if let Some(CheckedTy::Named(def, _)) = self.checked_of(cx, e) {
                    self.field_refinements(cx, v.clone(), ty, &def)?;
                    self.invariants(cx, v.clone(), bt, &def)?;
                }
                Ok(v)
            }
            ExprKind::Try(inner) => self.try_expr(cx, e, inner),
            ExprKind::Lambda { params, body, .. } => self.lambda(cx, e, params, body),
            ExprKind::Error => Err(self.unsupported(m, e.span, "a broken expression")),
        }
    }

    /// A closure: the lambda's body becomes a function taking the closure
    /// first, which reads the captured values from it.
    fn lambda(
        &mut self,
        cx: &mut Cx,
        e: &'a Expr,
        params: &'a [LambdaParam],
        body: &'a Block,
    ) -> R<Operand> {
        let m = cx.module;
        let fn_ty = self.ty_of(cx, e)?;
        let Ty::Obj(fn_id) = fn_ty else {
            return Err(self.unsupported(m, e.span, "this lambda"));
        };
        let ObjType::Fn { params: ptys, ret } = self.types[fn_id].clone() else {
            return Err(self.unsupported(m, e.span, "this lambda"));
        };
        let mut captured: Vec<(String, Local)> = Vec::new();
        body.walk(&mut |x: &Expr| {
            if !matches!(x.kind, ExprKind::Name(_) | ExprKind::SelfRef) {
                return;
            }
            if let Some(d) = self.env.def_at(m, x.span)
                && let Some(l) = cx.names.get(&(m, d.0.clone()))
                && !captured.iter().any(|(c, _)| *c == d.0)
            {
                captured.push((d.0.clone(), *l));
            }
        });
        let capture_tys: Vec<Ty> = captured.iter().map(|(_, l)| cx.locals[*l]).collect();
        self.types.push(ObjType::Closure {
            captures: capture_tys,
        });
        let closure_ty = self.types.len() - 1;
        let mut inner = Cx::new(m);
        inner.subst = cx.subst.clone();
        inner.ret = ret;
        let env_local = inner.local(Ty::Obj(closure_ty));
        let mut fparams = vec![env_local];
        for (p, t) in params.iter().zip(&ptys) {
            let l = inner.local(*t);
            inner
                .names
                .insert((m, format!("local:{}", p.name.span.lo)), l);
            fparams.push(l);
        }
        for (i, (d, l)) in captured.iter().enumerate() {
            let v = inner.set(
                cx.locals[*l],
                Rvalue::Field {
                    obj: Operand::Local(env_local),
                    ty: closure_ty,
                    variant: 0,
                    index: i + 1,
                },
            );
            if let Operand::Local(nl) = v {
                inner.names.insert((m, d.clone()), nl);
            }
        }
        let result = inner.local(ret);
        let value = self.block(&mut inner, body)?;
        inner.emit(Stmt::Return(value));
        let fbody = inner.take();
        let func = self.push(
            Func {
                name: "lambda".to_string(),
                params: fparams,
                locals: inner.locals,
                ret,
                body: fbody,
                result,
                post: Vec::new(),
                outs: Vec::new(),
            },
            inner.callees,
        )?;
        cx.callees.insert(func);
        let captures = captured.iter().map(|(_, l)| Operand::Local(*l)).collect();
        Ok(cx.set(
            fn_ty,
            Rvalue::Closure {
                ty: closure_ty,
                func,
                captures,
            },
        ))
    }

    /// `Type.f(args)`: a method without `self`, written in Writ.
    fn static_method(
        &mut self,
        cx: &mut Cx,
        e: &'a Expr,
        owner: &DefId,
        name: &'a Ident,
        args: &'a [Arg],
    ) -> R<Operand> {
        let m = cx.module;
        let Some(method) = self.find_method(owner, &name.name) else {
            return Err(self.unsupported(m, name.span, "this static method"));
        };
        let Some(body) = method.body else {
            let what = format!("the built-in function `{}.{}`", short(&owner.0), name.name);
            return Err(self.unsupported(m, name.span, &what));
        };
        let subst = self.bind_generics(cx, method.module, method.sig, args, e);
        let ret = self.ty_of(cx, e)?;
        let values = self.args(cx, args)?;
        let bound = self.checks(
            cx,
            method.module,
            method.sig,
            None,
            values,
            e.span,
            subst.clone(),
        )?;
        let mut key = format!("{}#{}", owner.0, name.name);
        if !subst.is_empty() {
            key.push_str(&subst_key(&subst));
        }
        let func = self.lower_fn(key, method.module, method.sig, body, None, subst);
        cx.callees.insert(func);
        let site = self.site(m, e.span);
        let mut back = Vec::new();
        let places = self.var_places(method.sig, args, &bound, cx, &mut back);
        let call_args = bound.into_iter().map(Operand::Local).collect();
        let r = cx.set(
            ret,
            Rvalue::Call {
                func,
                args: call_args,
                site,
                back: back.clone(),
            },
        );
        for (place, l) in places.into_iter().zip(back) {
            self.assign(cx, place, Operand::Local(l))?;
        }
        Ok(r)
    }

    /// A named function as a value: a closure without captures whose code is
    /// a copy of the function taking the closure first.
    fn fn_value(
        &mut self,
        cx: &mut Cx,
        e: &'a Expr,
        def: &DefId,
        module: usize,
        sig: &'a FnSig,
        span: Span,
    ) -> R<Operand> {
        let m = cx.module;
        // `writ test` checks these where the value is applied, which varies.
        let refined = sig.params.iter().any(|p| match p {
            Param::Named { ty, .. } => self.refined(module, ty),
            _ => false,
        });
        let checked = !sig.requires.is_empty() || refined;
        let Some(body) = self.body_of(module, sig) else {
            let what = format!("the built-in function `{}` used as a value", sig.name.name);
            return Err(self.unsupported(m, span, &what));
        };
        let fn_ty = self.ty_of(cx, e)?;
        let mut subst = Subst::new();
        if let Some(found) = self.checked_of(cx, e) {
            let params = sig
                .params
                .iter()
                .filter_map(|p| match p {
                    Param::Named { ty, .. } => Some(self.env.lower(module, ty)),
                    _ => None,
                })
                .collect();
            let ret = sig
                .ret
                .as_ref()
                .map_or(CheckedTy::prim(checked::UNIT), |r| {
                    self.env.lower(module, r)
                });
            bind_params(&CheckedTy::Fn(params, Box::new(ret)), &found, &mut subst);
        }
        let key = format!("{}{}#value", def.0, subst_key(&subst));
        let closure_ty = match self.type_ids.get(&key) {
            Some(t) => *t,
            None => self.intern(
                key.clone(),
                ObjType::Closure {
                    captures: Vec::new(),
                },
            ),
        };
        self.prologue = checked;
        let func = self.lower_fn(key, module, sig, body, Some(Ty::Obj(closure_ty)), subst);
        self.prologue = false;
        cx.callees.insert(func);
        Ok(cx.set(
            fn_ty,
            Rvalue::Closure {
                ty: closure_ty,
                func,
                captures: Vec::new(),
            },
        ))
    }

    /// The IR type of an operand in the current function.
    fn operand_ty(cx: &Cx, o: &Operand) -> Ty {
        match o {
            Operand::Local(l) => cx.locals[*l],
            Operand::Int(_) => Ty::Int,
            Operand::Float(_) => Ty::Float,
            Operand::Bool(_) => Ty::Bool,
            Operand::Unit => Ty::Unit,
            Operand::Str(_) => Ty::Str,
            Operand::Null => Ty::Unit,
        }
    }

    /// Calls the closure `f` with `args`, blaming `site` for a too deep call.
    fn call_closure(
        &mut self,
        cx: &mut Cx,
        f: Operand,
        args: Vec<Operand>,
        ret: Ty,
        site: Site,
    ) -> R<Operand> {
        let Ty::Obj(fn_ty) = Self::operand_ty(cx, &f) else {
            return Err(self.unsupported(site.module, site.span, "calling this value"));
        };
        Ok(cx.set(
            ret,
            Rvalue::CallClosure {
                closure: f,
                fn_ty,
                args,
                site,
            },
        ))
    }

    /// Runs `body` on each item of `list` in order, as a loop.
    fn each(
        &mut self,
        cx: &mut Cx,
        list: Operand,
        item_ty: Ty,
        site: &Site,
        mut body: impl FnMut(&mut Self, &mut Cx, Operand) -> R<()>,
    ) -> R<()> {
        let list = cx.hold(Self::operand_ty(cx, &list), list);
        let i = cx.hold(Ty::Int, Operand::Int(0));
        let n = cx.set(
            Ty::Int,
            Rvalue::Runtime {
                op: RtOp::ListLen,
                args: vec![Operand::Local(list)],
            },
        );
        let (stmts, ()) = cx.nested(|cx| {
            let more = cx.set(
                Ty::Bool,
                Rvalue::Binary {
                    op: Op::Lt,
                    ty: Ty::Int,
                    lhs: Operand::Local(i),
                    rhs: n,
                    site: site.clone(),
                },
            );
            cx.emit(Stmt::If {
                cond: more,
                then: Vec::new(),
                els: vec![Stmt::Break],
            });
            let item = cx.set(
                item_ty,
                Rvalue::Runtime {
                    op: RtOp::ListAt,
                    args: vec![Operand::Local(list), Operand::Local(i)],
                },
            );
            body(self, cx, item)
        })?;
        let step = vec![Stmt::Set(
            i,
            Rvalue::Binary {
                op: Op::Add,
                ty: Ty::Int,
                lhs: Operand::Local(i),
                rhs: Operand::Int(1),
                site: site.clone(),
            },
        )];
        cx.emit(Stmt::Loop { body: stmts, step });
        Ok(())
    }

    fn interpolated(&mut self, cx: &mut Cx, parts: &'a [StrPart]) -> R<Operand> {
        let mut out = Operand::Str(String::new());
        for part in parts {
            let piece = match part {
                StrPart::Text(t) => Operand::Str(t.clone()),
                StrPart::Expr(x) => {
                    let v = self.expr(cx, x)?;
                    let t = self.ty_of(cx, x)?;
                    self.display(cx, v, t)
                }
            };
            let site = self.site(cx.module, Span::new(0, 0));
            out = cx.set(
                Ty::Str,
                Rvalue::Binary {
                    op: Op::Add,
                    ty: Ty::Str,
                    lhs: out,
                    rhs: piece,
                    site,
                },
            );
        }
        Ok(out)
    }

    /// A value as a string, as the interpreter prints it.
    fn display(&mut self, cx: &mut Cx, v: Operand, t: Ty) -> Operand {
        if let Ty::Obj(n) = t
            && let ObjType::Cap { id } = &self.types[n]
        {
            return Operand::Str(format!("<{}>", short(id)));
        }
        match t {
            Ty::Str => v,
            Ty::Unit => Operand::Str("Unit".to_string()),
            _ => cx.set(
                Ty::Str,
                Rvalue::Runtime {
                    op: RtOp::Display(t),
                    args: vec![v],
                },
            ),
        }
    }

    fn record(
        &mut self,
        cx: &mut Cx,
        e: &'a Expr,
        ctor: &'a Expr,
        fields: &'a [FieldInit],
    ) -> R<Operand> {
        let m = cx.module;
        let (def, ty, variant) = self.ctor(cx, ctor, e)?;
        let order: Vec<String> = self.data(ty)[variant]
            .fields
            .iter()
            .map(|(n, _)| n.clone())
            .collect();
        let mut values = Vec::new();
        for name in &order {
            let Some(fi) = fields.iter().find(|fi| fi.name.name == *name) else {
                return Err(self.unsupported(m, e.span, "a record with a missing field"));
            };
            values.push(self.expr(cx, &fi.value)?);
        }
        let v = cx.set(
            Ty::Obj(ty),
            Rvalue::New {
                ty,
                variant,
                fields: values,
            },
        );
        self.field_refinements(cx, v.clone(), ty, &def)?;
        self.invariants(cx, v.clone(), Ty::Obj(ty), &def)?;
        Ok(v)
    }

    fn try_expr(&mut self, cx: &mut Cx, e: &'a Expr, inner: &'a Expr) -> R<Operand> {
        let m = cx.module;
        let v = self.expr(cx, inner)?;
        let Ty::Obj(ty) = self.ty_of(cx, inner)? else {
            return Err(self.unsupported(m, e.span, "`?` here"));
        };
        let Ty::Obj(ret) = cx.ret else {
            return Err(self.unsupported(m, e.span, "`?` in this function"));
        };
        let failed = self.data(ty)[1].clone();
        let Some(ret_variant) = self.variant_index(ret, &failed.name) else {
            return Err(self.unsupported(m, e.span, "`?` in this function"));
        };
        let out_ty = self.ty_of(cx, e)?;
        let res = cx.local(out_ty);
        let site = self.site(m, e.span);
        let tag = cx.set(Ty::Int, Rvalue::Tag(v.clone()));
        let ok = cx.set(
            Ty::Bool,
            Rvalue::Binary {
                op: Op::Eq,
                ty: Ty::Int,
                lhs: tag,
                rhs: Operand::Int(0),
                site,
            },
        );
        let has_payload = !self.data(ty)[0].fields.is_empty();
        let (then, ()) = cx.nested(|cx| {
            if out_ty != Ty::Unit && has_payload {
                cx.emit(Stmt::Set(
                    res,
                    Rvalue::Field {
                        obj: v.clone(),
                        ty,
                        variant: 0,
                        index: 0,
                    },
                ));
            }
            Ok(())
        })?;
        let (els, ()) = cx.nested(|cx| {
            let mut fields = Vec::new();
            if let Some((_, fty)) = failed.fields.first() {
                fields.push(cx.set(
                    *fty,
                    Rvalue::Field {
                        obj: v.clone(),
                        ty,
                        variant: 1,
                        index: 0,
                    },
                ));
            }
            let back = cx.set(
                Ty::Obj(ret),
                Rvalue::New {
                    ty: ret,
                    variant: ret_variant,
                    fields,
                },
            );
            cx.emit(Stmt::Return(back));
            Ok(())
        })?;
        cx.emit(Stmt::If {
            cond: ok,
            then,
            els,
        });
        Ok(Operand::Local(res))
    }

    fn name(&mut self, cx: &mut Cx, e: &'a Expr, span: Span) -> R<Operand> {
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
            Some(Item::Variant { enum_id, index, .. }) => {
                if enum_id.0 == checked::UNIT {
                    return Ok(Operand::Unit);
                }
                let index = *index;
                let Ty::Obj(ty) = self.ty_of(cx, e)? else {
                    return Err(self.unsupported(m, span, "this variant"));
                };
                Ok(cx.set(
                    Ty::Obj(ty),
                    Rvalue::New {
                        ty,
                        variant: index,
                        fields: Vec::new(),
                    },
                ))
            }
            Some(Item::Fn { module, sig }) => self.fn_value(cx, e, &def, *module, sig, span),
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
        let site = self.site(m, span);
        let arith = match op {
            BinOp::Add => Some(Op::Add),
            BinOp::Sub => Some(Op::Sub),
            BinOp::Mul => Some(Op::Mul),
            BinOp::Div => Some(Op::Div),
            BinOp::Rem => Some(Op::Rem),
            _ => None,
        };
        match arith {
            Some(op) if matches!(ty, Ty::Int | Ty::Float) || (ty == Ty::Str && op == Op::Add) => {
                Ok(cx.set(
                    ty,
                    Rvalue::Binary {
                        op,
                        ty,
                        lhs: a,
                        rhs: b,
                        site,
                    },
                ))
            }
            Some(_) => Err(self.unsupported(m, span, "this operator on these operands")),
            None => {
                let op = self.comparison(m, op, span)?;
                self.compare(cx, op, ty, a, b, site)
            }
        }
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
        let matched = cx.hold(Ty::Bool, Operand::Bool(false));
        for arm in arms {
            let (stmts, ()) = cx.nested(|cx| {
                let cond = self.pattern(cx, &arm.pattern, v.clone(), vt)?;
                let (mut taken, value) = cx.nested(|cx| self.block(cx, &arm.body))?;
                taken.push(Stmt::Set(res, Rvalue::Use(value)));
                taken.push(Stmt::Set(matched, Rvalue::Use(Operand::Bool(true))));
                let inner = match &arm.guard {
                    Some(g) => {
                        let (mut guard, ok) = cx.nested(|cx| self.expr(cx, g))?;
                        guard.push(Stmt::If {
                            cond: ok,
                            then: taken,
                            els: Vec::new(),
                        });
                        guard
                    }
                    None => taken,
                };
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

    /// Whether `v` matches `p`, binding its names along the way.
    fn pattern(&mut self, cx: &mut Cx, p: &'a Pattern, v: Operand, vt: Ty) -> R<Operand> {
        let m = cx.module;
        let literal = match &p.kind {
            PatternKind::Wildcard => return Ok(Operand::Bool(true)),
            PatternKind::Binding(_) => {
                let l = cx.hold(vt, v);
                cx.names.insert((m, format!("local:{}", p.span.lo)), l);
                return Ok(Operand::Bool(true));
            }
            PatternKind::Lit { negative, lit } => match lit {
                Lit::Int(t) => {
                    let n = crate::interp::parse_int(t).map(|n| if *negative { -n } else { n });
                    match n {
                        Some(n) => Operand::Int(n),
                        None => {
                            return Err(self.unsupported(m, p.span, "an integer beyond 128 bits"));
                        }
                    }
                }
                Lit::Float(t) => {
                    let x: f64 = t.replace('_', "").parse().unwrap_or(f64::NAN);
                    Operand::Float(if *negative { -x } else { x })
                }
                Lit::Bool(b) => Operand::Bool(*b),
                Lit::Str(s) => Operand::Str(s.clone()),
            },
            PatternKind::Ctor { path, payload } => {
                return self.ctor_pattern(cx, p, path, payload, v, vt);
            }
            PatternKind::Error => return Err(self.unsupported(m, p.span, "a broken pattern")),
        };
        let site = self.site(m, p.span);
        self.compare(cx, Op::Eq, vt, v, literal, site)
    }

    fn ctor_pattern(
        &mut self,
        cx: &mut Cx,
        p: &'a Pattern,
        path: &'a [Ident],
        payload: &'a CtorPayload,
        v: Operand,
        vt: Ty,
    ) -> R<Operand> {
        let m = cx.module;
        let Some(def) = path
            .last()
            .and_then(|i| self.env.def_at(m, i.span))
            .cloned()
        else {
            return Err(self.unsupported(m, p.span, "this pattern"));
        };
        let Ty::Obj(ty) = vt else {
            // The only constructor of `Unit`.
            return Ok(Operand::Bool(true));
        };
        let variant = match self.env.items.get(&def) {
            Some(Item::Variant { index, .. }) => *index,
            _ => 0,
        };
        let res = cx.hold(Ty::Bool, Operand::Bool(false));
        let site = self.site(m, p.span);
        let same = if matches!(self.types[ty], ObjType::Data { record: true, .. }) {
            Operand::Bool(true)
        } else {
            let tag = cx.set(Ty::Int, Rvalue::Tag(v.clone()));
            cx.set(
                Ty::Bool,
                Rvalue::Binary {
                    op: Op::Eq,
                    ty: Ty::Int,
                    lhs: tag,
                    rhs: Operand::Int(variant as i128),
                    site,
                },
            )
        };
        let subs: Vec<(usize, &'a Pattern)> = match payload {
            CtorPayload::None => Vec::new(),
            CtorPayload::Positional(inner) => vec![(0, &**inner)],
            CtorPayload::Fields { fields, .. } => {
                let mut out = Vec::new();
                for fp in fields {
                    let Some(i) = self.data(ty)[variant]
                        .fields
                        .iter()
                        .position(|(n, _)| *n == fp.name.name)
                    else {
                        return Err(self.unsupported(m, fp.name.span, "this field"));
                    };
                    out.push((i, &fp.pattern));
                }
                out
            }
        };
        let (then, ()) = cx.nested(|cx| {
            // Each sub-pattern is tried only while the ones before it match.
            let mut tests = Vec::new();
            for (i, sub) in subs {
                let fty = self.field_ty(ty, variant, i);
                let (stmts, ok) = cx.nested(|cx| {
                    let f = cx.set(
                        fty,
                        Rvalue::Field {
                            obj: v.clone(),
                            ty,
                            variant,
                            index: i,
                        },
                    );
                    self.pattern(cx, sub, f, fty)
                })?;
                tests.push((stmts, ok));
            }
            let mut tail = vec![Stmt::Set(res, Rvalue::Use(Operand::Bool(true)))];
            for (mut stmts, ok) in tests.into_iter().rev() {
                stmts.push(Stmt::If {
                    cond: ok,
                    then: tail,
                    els: Vec::new(),
                });
                tail = stmts;
            }
            for s in tail {
                cx.emit(s);
            }
            Ok(())
        })?;
        cx.emit(Stmt::If {
            cond: same,
            then,
            els: Vec::new(),
        });
        Ok(Operand::Local(res))
    }

    // ------------------------------------------------------------ calls

    fn call(&mut self, cx: &mut Cx, e: &'a Expr, callee: &'a Expr, args: &'a [Arg]) -> R<Operand> {
        let m = cx.module;
        let target = match &callee.kind {
            ExprKind::Name(_) => Some(callee.span),
            ExprKind::Field { name, .. } => Some(name.span),
            _ => None,
        };
        if let Some(def) = target.and_then(|s| self.env.def_at(m, s)).cloned() {
            if def.0 == "builtin::old" {
                if let Some(l) = cx.olds.get(&(m, e.span)) {
                    return Ok(Operand::Local(*l));
                }
                return match args {
                    [arg] => self.expr(cx, &arg.value),
                    _ => Err(self.unsupported(m, e.span, "`old` without one argument")),
                };
            }
            if def.0.starts_with("local:") {
                let f = self.place(cx, callee.span)?;
                let ret = self.ty_of(cx, e)?;
                let values = self.args(cx, args)?;
                let site = self.site(m, e.span);
                let args = values.into_iter().map(|(_, v, _)| v).collect();
                return self.call_closure(cx, Operand::Local(f), args, ret, site);
            }
            match self.env.items.get(&def) {
                Some(Item::Fn { module: cm, sig }) => {
                    let subst = self.bind_generics(cx, *cm, sig, args, e);
                    let ret = self.ty_of(cx, e)?;
                    let values = self.args(cx, args)?;
                    return self.call_fn(cx, &def, (values, args), e.span, ret, subst);
                }
                Some(Item::Variant { index, .. }) => {
                    let index = *index;
                    let Ty::Obj(ty) = self.ty_of(cx, e)? else {
                        return Err(self.unsupported(m, e.span, "this variant"));
                    };
                    let mut fields = Vec::new();
                    for a in args.iter().take(1) {
                        fields.push(self.expr(cx, &a.value)?);
                    }
                    return Ok(cx.set(
                        Ty::Obj(ty),
                        Rvalue::New {
                            ty,
                            variant: index,
                            fields,
                        },
                    ));
                }
                _ => {}
            }
        }
        let ExprKind::Field { base, name } = &callee.kind else {
            let f = self.expr(cx, callee)?;
            let ret = self.ty_of(cx, e)?;
            let values = self.args(cx, args)?;
            let site = self.site(m, e.span);
            let args = values.into_iter().map(|(_, v, _)| v).collect();
            return self.call_closure(cx, f, args, ret, site);
        };
        // A nested type (`Url.Query.parse`) is named by its last segment, as in the interpreter.
        let base_span = match &base.kind {
            ExprKind::Field { name, .. } => name.span,
            _ => base.span,
        };
        let base_def = self.env.def_at(m, base_span).cloned();
        let static_type = base_def.as_ref().filter(|d| {
            matches!(
                self.env.items.get(d),
                Some(Item::Extern { .. } | Item::Record { .. } | Item::Enum { .. })
            )
        });
        if let Some(owner) = static_type {
            if owner.0 == checked::LIST && matches!(name.name.as_str(), "empty" | "with_capacity") {
                let lt = self.ty_of(cx, e)?;
                let Ty::Obj(t) = lt else {
                    return Err(self.unsupported(m, e.span, "this list"));
                };
                // The capacity is only a hint, but it is still evaluated.
                self.args(cx, args)?;
                return Ok(cx.set(
                    lt,
                    Rvalue::Runtime {
                        op: RtOp::ListNew(t),
                        args: Vec::new(),
                    },
                ));
            }
            if owner.0 == "std.tasks::Tasks"
                && let Some(runtime) = match name.name.as_str() {
                    "cores" => Some("writ_tasks_cores"),
                    "forking" => Some("writ_tasks_forking"),
                    "fork" => Some("writ_tasks_fork"),
                    "deliver" => Some("writ_tasks_deliver"),
                    "collect" => Some("writ_tasks_collect"),
                    "status" => Some("writ_tasks_status"),
                    _ => None,
                }
            {
                let ret = self.ty_of(cx, e)?;
                let values = self.args(cx, args)?;
                let args = values.into_iter().map(|(_, v, _)| v).collect();
                let op = RtOp::Native {
                    name: runtime,
                    list: None,
                };
                return Ok(cx.set(ret, Rvalue::Runtime { op, args }));
            }
            if owner.0 == "std.http::Http" && name.name == "head_parts" {
                let ret = self.ty_of(cx, e)?;
                let Ty::Obj(list) = ret else {
                    return Err(self.unsupported(m, name.span, "`Http.head_parts` here"));
                };
                let values = self.args(cx, args)?;
                let args = values.into_iter().map(|(_, v, _)| v).collect();
                let op = RtOp::Native {
                    name: "writ_http_head",
                    list: Some(list),
                };
                return Ok(cx.set(ret, Rvalue::Runtime { op, args }));
            }
            if owner.0 == "std.json::Json" && name.name == "compact" {
                let ret = self.ty_of(cx, e)?;
                let values = self.args(cx, args)?;
                let args = values.into_iter().map(|(_, v, _)| v).collect();
                let op = RtOp::Native {
                    name: "writ_json_compact",
                    list: None,
                };
                return Ok(cx.set(ret, Rvalue::Runtime { op, args }));
            }
            if owner.0 == "std.json::Json" && name.name == "quoted" {
                let ret = self.ty_of(cx, e)?;
                let values = self.args(cx, args)?;
                let args = values.into_iter().map(|(_, v, _)| v).collect();
                let op = RtOp::Native {
                    name: "writ_json_quote",
                    list: None,
                };
                return Ok(cx.set(ret, Rvalue::Runtime { op, args }));
            }
            if owner.0 == checked::STRING && name.name == "from_codes" {
                let ret = self.ty_of(cx, e)?;
                let Ty::Obj(opt) = ret else {
                    return Err(self.unsupported(m, e.span, "`String.from_codes` here"));
                };
                let values = self.args(cx, args)?;
                let args = values.into_iter().map(|(_, v, _)| v).collect();
                let op = RtOp::StrFromCodes(opt);
                return Ok(cx.set(ret, Rvalue::Runtime { op, args }));
            }
            if owner.0 == checked::FLOAT
                && matches!(name.name.as_str(), "from_bits" | "from_bits32")
            {
                let method = self
                    .find_method(owner, &name.name)
                    .ok_or_else(|| self.unsupported(m, name.span, "this conversion"))?;
                let values = self.args(cx, args)?;
                let bound = self.checks(
                    cx,
                    method.module,
                    method.sig,
                    None,
                    values,
                    e.span,
                    Subst::new(),
                )?;
                let op = RtOp::FloatBits(if name.name == "from_bits" { 1 } else { 3 });
                let args = bound.into_iter().map(Operand::Local).collect();
                return Ok(cx.set(Ty::Float, Rvalue::Runtime { op, args }));
            }
            if owner.0 == BITS {
                let code = [
                    "bit_and",
                    "bit_or",
                    "xor",
                    "bit_not",
                    "shift_left",
                    "shift_right",
                    "rotate_left",
                    "rotate_right",
                    "count_ones",
                ]
                .iter()
                .position(|n| *n == name.name)
                .ok_or_else(|| self.unsupported(m, name.span, "this bit operation"))?;
                let method = self
                    .find_method(owner, &name.name)
                    .ok_or_else(|| self.unsupported(m, name.span, "this bit operation"))?;
                let values = self.args(cx, args)?;
                let bound = self.checks(
                    cx,
                    method.module,
                    method.sig,
                    None,
                    values,
                    e.span,
                    Subst::new(),
                )?;
                let mut args: Vec<Operand> = bound.into_iter().map(Operand::Local).collect();
                args.resize(2, Operand::Int(0));
                let op = RtOp::Bits(code as i64);
                return Ok(cx.set(Ty::Int, Rvalue::Runtime { op, args }));
            }
            if owner.0 == BYTES && matches!(name.name.as_str(), "empty" | "of") {
                let bt = self.ty_of(cx, e)?;
                let values = self.args(cx, args)?;
                let (op, args) = if name.name == "empty" {
                    (RtOp::BytesEmpty, Vec::new())
                } else {
                    // `of` checks its items' refinement, as the interpreter does.
                    let method = self
                        .find_method(owner, "of")
                        .ok_or_else(|| self.unsupported(m, name.span, "`Bytes.of`"))?;
                    let bound = self.checks(
                        cx,
                        method.module,
                        method.sig,
                        None,
                        values,
                        e.span,
                        Subst::new(),
                    )?;
                    (
                        RtOp::BytesOf,
                        bound.into_iter().map(Operand::Local).collect(),
                    )
                };
                return Ok(cx.set(bt, Rvalue::Runtime { op, args }));
            }
            let collection = (owner.0 == MAP || owner.0 == SET) && name.name == "empty";
            if collection || (owner.0 == SET && name.name == "of") {
                let mt = self.ty_of(cx, e)?;
                let Ty::Obj(t) = mt else {
                    return Err(self.unsupported(m, e.span, "this collection"));
                };
                let values = self.args(cx, args)?;
                let (op, args) = if collection {
                    (RtOp::MapNew(t), Vec::new())
                } else {
                    (
                        RtOp::SetOf(t),
                        values.into_iter().map(|(_, v, _)| v).collect(),
                    )
                };
                return Ok(cx.set(mt, Rvalue::Runtime { op, args }));
            }
            return self.static_method(cx, e, owner, name, args);
        }
        self.method_call(cx, e, base, name, args)
    }

    /// What each generic parameter of `sig` stands for at the call `e`.
    fn bind_generics(&self, cx: &Cx, cm: usize, sig: &FnSig, args: &[Arg], e: &Expr) -> Subst {
        // Also binds an enclosing impl's parameters, for its static methods.
        let mut out = Subst::new();
        if let (Some(r), Some(found)) = (&sig.ret, self.checked_of(cx, e)) {
            bind_params(&self.env.lower(cm, r), &found, &mut out);
        }
        let named: Vec<(&Ident, &Type)> = sig
            .params
            .iter()
            .filter_map(|p| match p {
                Param::Named { name, ty, .. } => Some((name, ty)),
                _ => None,
            })
            .collect();
        let mut positional = 0..named.len();
        for a in args {
            let slot = match &a.label {
                Some(l) => named.iter().position(|(n, _)| n.name == l.name),
                None => positional.next(),
            };
            if let (Some(slot), Some(found)) = (slot, self.checked_of(cx, &a.value)) {
                bind_params(&self.env.lower(cm, named[slot].1), &found, &mut out);
            }
        }
        out
    }

    fn args(&mut self, cx: &mut Cx, args: &'a [Arg]) -> R<Vec<(Option<String>, Operand, Ty)>> {
        let mut values = Vec::new();
        for a in args {
            let v = self.expr(cx, &a.value)?;
            let t = self.ty_of(cx, &a.value)?;
            values.push((a.label.as_ref().map(|l| l.name.clone()), v, t));
        }
        Ok(values)
    }

    /// The method `name` declared for the type `owner`.
    fn find_method(&self, owner: &DefId, name: &str) -> Option<MethodDecl<'a>> {
        for imp in &self.env.impls {
            if imp.target.as_ref() != Some(owner) {
                continue;
            }
            for meth in &imp.decl.methods {
                if meth.decl.sig.name.name == name {
                    return Some(MethodDecl {
                        module: imp.module,
                        sig: &meth.decl.sig,
                        body: (!meth.external).then_some(&meth.decl.body),
                        generics: self.env.generic_ids(imp.module, &imp.decl.generics),
                    });
                }
            }
        }
        None
    }

    /// A method records, enums and lists get from their fields (`compare`).
    fn derived_method(&self, name: &str) -> Option<MethodDecl<'a>> {
        crate::types::env::DERIVED.iter().find_map(|iface| {
            let Some(Item::Interface { module, decl }) =
                self.env.items.get(&DefId(iface.to_string()))
            else {
                return None;
            };
            let sig = decl.methods.iter().find(|s| s.name.name == name)?;
            Some(MethodDecl {
                module: *module,
                sig,
                body: None,
                generics: Vec::new(),
            })
        })
    }

    /// `Less`, `Equal` or `Greater` for a comparison result of -1, 0 or 1.
    fn ordering(&mut self, cx: &mut Cx, e: &Expr, c: Operand, ret: Ty) -> R<Operand> {
        let Ty::Obj(t) = ret else {
            return Err(self.unsupported(cx.module, e.span, "`compare` here"));
        };
        let site = self.site(cx.module, e.span);
        let res = cx.local(ret);
        let variant = |v: usize| {
            vec![Stmt::Set(
                res,
                Rvalue::New {
                    ty: t,
                    variant: v,
                    fields: Vec::new(),
                },
            )]
        };
        let below = cx.set(
            Ty::Bool,
            Rvalue::Binary {
                op: Op::Lt,
                ty: Ty::Int,
                lhs: c.clone(),
                rhs: Operand::Int(0),
                site: site.clone(),
            },
        );
        let (els, ()) = cx.nested(|cx| {
            let same = cx.set(
                Ty::Bool,
                Rvalue::Binary {
                    op: Op::Eq,
                    ty: Ty::Int,
                    lhs: c,
                    rhs: Operand::Int(0),
                    site,
                },
            );
            cx.emit(Stmt::If {
                cond: same,
                then: variant(1),
                els: variant(2),
            });
            Ok(())
        })?;
        cx.emit(Stmt::If {
            cond: below,
            then: variant(0),
            els,
        });
        Ok(Operand::Local(res))
    }

    fn method_call(
        &mut self,
        cx: &mut Cx,
        e: &'a Expr,
        base: &'a Expr,
        name: &'a Ident,
        args: &'a [Arg],
    ) -> R<Operand> {
        let m = cx.module;
        let recv = self.expr(cx, base)?;
        let recv_ty = self.ty_of(cx, base)?;
        let checked_recv = self.checked_of(cx, base);
        let owner = match &checked_recv {
            Some(CheckedTy::Named(d, _)) => d.clone(),
            _ => return Err(self.unsupported(m, name.span, "a method on this value")),
        };
        if let Some(Item::Interface { .. }) = self.env.items.get(&owner) {
            return self.dispatch(cx, e, base, name, args, recv, recv_ty, &owner);
        }
        let Some(method) = self
            .find_method(&owner, &name.name)
            .or_else(|| self.derived_method(&name.name))
        else {
            return self.field_call(cx, e, name, args, recv, recv_ty);
        };
        let ret = self.ty_of(cx, e)?;
        // A generic impl's and the method's own parameters.
        let mut subst = self.bind_generics(cx, method.module, method.sig, args, e);
        if let Some(CheckedTy::Named(_, targs)) = &checked_recv {
            for (id, t) in method.generics.iter().zip(targs) {
                subst.insert(id.clone(), t.clone());
            }
        }
        let values = self.args(cx, args)?;
        let recv_local = cx.hold(recv_ty, recv);
        if let Some((span, l)) = cx.consume
            && span == e.span
            && method.body.is_some()
        {
            // `x` is overwritten by the result: give the method the only reference.
            cx.emit(Stmt::Set(l, Rvalue::Use(Operand::Null)));
        }
        let call = MethodCall {
            e,
            base,
            args,
            owner: &owner,
            recv: recv_local,
            recv_ty,
            ret,
        };
        self.invoke_method(cx, &call, &method, values, subst)
    }

    /// Calls `method` on a receiver already evaluated, with its checks; a
    /// `var self` or `var` parameter is written back to its place.
    fn invoke_method(
        &mut self,
        cx: &mut Cx,
        call: &MethodCall<'a, '_>,
        method: &MethodDecl<'a>,
        values: Vec<(Option<String>, Operand, Ty)>,
        subst: Subst,
    ) -> R<Operand> {
        let m = cx.module;
        let e = call.e;
        let bound = self.checks(
            cx,
            method.module,
            method.sig,
            Some(call.recv),
            values,
            e.span,
            subst.clone(),
        )?;
        let mut all = vec![Operand::Local(call.recv)];
        all.extend(bound.iter().map(|l| Operand::Local(*l)));
        let Some(body) = method.body else {
            return self.builtin(
                cx,
                e,
                call.owner,
                &method.sig.name.name,
                all,
                call.recv_ty,
                call.ret,
            );
        };
        let mut key = format!("{}#{}", call.owner.0, method.sig.name.name);
        if !subst.is_empty() {
            key.push_str(&subst_key(&subst));
        }
        let func = self.lower_fn(
            key,
            method.module,
            method.sig,
            body,
            Some(call.recv_ty),
            subst,
        );
        cx.callees.insert(func);
        let site = self.site(m, e.span);
        let mut back = Vec::new();
        let var_self = method
            .sig
            .params
            .iter()
            .any(|p| matches!(p, Param::VarSelf(_)));
        if var_self {
            back.push(cx.local(call.recv_ty));
            // The receiver is written back after the call: until then, the
            // method holds the only reference and can update it in place.
            if matches!(call.base.kind, ExprKind::Name(_) | ExprKind::SelfRef)
                && call.recv_ty.is_heap()
                && let Ok(place) = self.place(cx, call.base.span)
            {
                cx.emit(Stmt::Set(place, Rvalue::Use(Operand::Null)));
            }
        }
        let places = self.var_places(method.sig, call.args, &bound, cx, &mut back);
        let r = cx.set(
            call.ret,
            Rvalue::Call {
                func,
                args: all,
                site,
                back: back.clone(),
            },
        );
        let mut backs = back.into_iter();
        if var_self && let Some(l) = backs.next() {
            self.assign(cx, call.base, Operand::Local(l))?;
        }
        for (place, l) in places.into_iter().zip(backs) {
            self.assign(cx, place, Operand::Local(l))?;
        }
        Ok(r)
    }

    /// The argument expressions passed to `sig`'s `var` parameters, in
    /// parameter order, with a fresh local for each final value in `back`.
    fn var_places(
        &self,
        sig: &FnSig,
        args: &'a [Arg],
        bound: &[Local],
        cx: &mut Cx,
        back: &mut Vec<Local>,
    ) -> Vec<&'a Expr> {
        let named: Vec<(&Ident, bool)> = sig
            .params
            .iter()
            .filter_map(|p| match p {
                Param::Named { name, mutable, .. } => Some((name, *mutable)),
                _ => None,
            })
            .collect();
        let mut by_slot: Vec<Option<&'a Expr>> = vec![None; named.len()];
        let mut positional = 0..named.len();
        for a in args {
            let slot = match &a.label {
                Some(l) => named.iter().position(|(n, _)| n.name == l.name),
                None => positional.next(),
            };
            if let Some(slot) = slot {
                by_slot[slot] = Some(&a.value);
            }
        }
        let mut places = Vec::new();
        for (slot, (_, mutable)) in named.iter().enumerate() {
            if let (true, Some(place)) = (*mutable, by_slot[slot]) {
                places.push(place);
                back.push(cx.local(cx.locals[bound[slot]]));
                // As for `var self`: the argument is written back after the call, so until
                // then the callee holds the only reference and can update it in place.
                if matches!(place.kind, ExprKind::Name(_))
                    && let Ok(l) = self.place(cx, place.span)
                    && cx.locals[l].is_heap()
                {
                    cx.emit(Stmt::Set(l, Rvalue::Use(Operand::Null)));
                }
            }
        }
        places
    }

    /// A method call on an interface value: dispatched on the type of the
    /// object, to the method of that type's `impl`.
    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &mut self,
        cx: &mut Cx,
        e: &'a Expr,
        base: &'a Expr,
        name: &'a Ident,
        args: &'a [Arg],
        recv: Operand,
        recv_ty: Ty,
        owner: &DefId,
    ) -> R<Operand> {
        let m = cx.module;
        let generic = self
            .env
            .impls
            .iter()
            .any(|i| i.iface.as_ref() == Some(owner) && !i.decl.generics.is_empty());
        if generic {
            return self.dispatch_later(cx, e, name, args, recv, recv_ty, owner);
        }
        let ret = self.ty_of(cx, e)?;
        let values = self.args(cx, args)?;
        let recv_local = cx.hold(recv_ty, recv);
        let site = self.site(m, name.span);
        let type_id = cx.set(Ty::Int, Rvalue::TypeId(Operand::Local(recv_local)));
        let res = cx.local(ret);
        let mut chain = vec![Stmt::Fail {
            message: vec![
                Part::Text(format!("no method `{}` on ", name.name)),
                Part::Value(Operand::Local(recv_local), recv_ty),
            ],
            site: site.clone(),
        }];
        let impls: Vec<(DefId, usize, &'a ImplDecl)> = self
            .env
            .impls
            .iter()
            .filter(|i| i.iface.as_ref() == Some(owner))
            .filter_map(|i| i.target.clone().map(|t| (t, i.module, i.decl)))
            .collect();
        for (target, module, decl) in impls.into_iter().rev() {
            let Some(meth) = decl
                .methods
                .iter()
                .find(|x| x.decl.sig.name.name == name.name)
            else {
                continue;
            };
            let method = MethodDecl {
                module,
                sig: &meth.decl.sig,
                body: (!meth.external).then_some(&meth.decl.body),
                generics: Vec::new(),
            };
            let (t, unboxed) =
                match self.ir_ty(m, e.span, &CheckedTy::Named(target.clone(), Vec::new()))? {
                    Ty::Obj(t) => (t, None),
                    _ if meth
                        .decl
                        .sig
                        .params
                        .iter()
                        .any(|p| matches!(p, Param::VarSelf(_))) =>
                    {
                        let what = "a `var self` method of a primitive through an interface";
                        return Err(self.unsupported(m, e.span, what));
                    }
                    _ => {
                        let (bx, inner) = self.box_type(&target.0);
                        (bx, Some(inner))
                    }
                };
            let (stmts, ()) = cx.nested(|cx| {
                let is = cx.set(
                    Ty::Bool,
                    Rvalue::Binary {
                        op: Op::Eq,
                        ty: Ty::Int,
                        lhs: type_id.clone(),
                        rhs: Operand::Int(t as i128),
                        site: site.clone(),
                    },
                );
                let (then, ()) = cx.nested(|cx| {
                    let (recv, recv_ty) = match unboxed {
                        Some(inner) => {
                            let field = Rvalue::Field {
                                obj: Operand::Local(recv_local),
                                ty: t,
                                variant: 0,
                                index: 0,
                            };
                            let Operand::Local(u) = cx.set(inner, field) else {
                                unreachable!("cx.set gives a local")
                            };
                            (u, inner)
                        }
                        None => (recv_local, Ty::Obj(t)),
                    };
                    let call = MethodCall {
                        e,
                        base,
                        args,
                        owner: &target,
                        recv,
                        recv_ty,
                        ret,
                    };
                    let r = self.invoke_method(cx, &call, &method, values.clone(), Subst::new())?;
                    cx.emit(Stmt::Set(res, Rvalue::Use(r)));
                    Ok(())
                })?;
                cx.emit(Stmt::If {
                    cond: is,
                    then,
                    els: std::mem::take(&mut chain),
                });
                Ok(())
            })?;
            chain = stmts;
        }
        for s in chain {
            cx.emit(s);
        }
        Ok(Operand::Local(res))
    }

    /// A call of an interface method some generic type implements: through
    /// a dispatcher whose body waits until every instance is known. It is
    /// called as a closure, so a method's preconditions blame this call.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_later(
        &mut self,
        cx: &mut Cx,
        e: &'a Expr,
        name: &'a Ident,
        args: &'a [Arg],
        recv: Operand,
        recv_ty: Ty,
        owner: &DefId,
    ) -> R<Operand> {
        let m = cx.module;
        let ret = self.ty_of(cx, e)?;
        let Some(Item::Interface { decl, .. }) = self.env.items.get(owner) else {
            return Err(self.unsupported(m, name.span, "this interface"));
        };
        let Some(sig) = decl.methods.iter().find(|s| s.name.name == name.name) else {
            return Err(self.unsupported(m, name.span, "this interface method"));
        };
        if sig.params.iter().any(|p| matches!(p, Param::VarSelf(_))) {
            return Err(self.unsupported(
                m,
                name.span,
                "a `var self` method of an interface some generic type implements",
            ));
        }
        let names: Vec<&str> = sig
            .params
            .iter()
            .filter_map(|p| match p {
                Param::Named { name, .. } => Some(name.name.as_str()),
                _ => None,
            })
            .collect();
        let values = self.args(cx, args)?;
        let mut ordered: Vec<Option<(Operand, Ty)>> = vec![None; names.len()];
        let mut next = 0;
        for (label, v, t) in values {
            let slot = match &label {
                Some(l) => names.iter().position(|n| n == l),
                None => {
                    next += 1;
                    Some(next - 1)
                }
            };
            match slot {
                Some(i) if i < ordered.len() => ordered[i] = Some((v, t)),
                _ => return Err(self.unsupported(m, name.span, "an argument without a parameter")),
            }
        }
        let ordered: Vec<(Operand, Ty)> = ordered
            .into_iter()
            .collect::<Option<_>>()
            .ok_or_else(|| self.unsupported(m, name.span, "a call with a missing argument"))?;
        let mut params = vec![recv_ty];
        params.extend(ordered.iter().map(|(_, t)| *t));
        let key = format!("dispatch#{}#{}#{params:?}#{ret:?}", owner.0, name.name);
        let closure_ty = self.interned(
            format!("{key} closure"),
            ObjType::Closure {
                captures: Vec::new(),
            },
        );
        let func = match self.dispatchers.iter().find(|d| {
            d.iface == *owner && d.method == name.name && d.params == params && d.ret == ret
        }) {
            Some(d) => d.func,
            None => {
                let func = self.funcs.len();
                self.funcs.push(None);
                self.calls.push(HashSet::new());
                self.by_key.insert(key.clone(), func);
                self.dispatchers.push(Dispatcher {
                    iface: owner.clone(),
                    method: name.name.clone(),
                    params: params.clone(),
                    ret,
                    func,
                    closure: closure_ty,
                    module: m,
                    span: name.span,
                    built: usize::MAX,
                });
                func
            }
        };
        let fn_ty = self.interned(
            format!("{key} fn"),
            ObjType::Fn {
                params: params.clone(),
                ret,
            },
        );
        cx.callees.insert(func);
        let f = cx.set(
            Ty::Obj(fn_ty),
            Rvalue::Closure {
                ty: closure_ty,
                func,
                captures: Vec::new(),
            },
        );
        let mut call_args = vec![recv];
        call_args.extend(ordered.into_iter().map(|(v, _)| v));
        let site = self.site(m, e.span);
        self.call_closure(cx, f, call_args, ret, site)
    }

    /// Builds (again) the body of dispatcher `i`: a test of the receiver's
    /// type number against every type implementing the interface so far.
    fn build_dispatcher(&mut self, i: usize) {
        let (iface, method, params, ret, func, module, span, closure_ty) = {
            let d = &self.dispatchers[i];
            (
                d.iface.clone(),
                d.method.clone(),
                d.params.clone(),
                d.ret,
                d.func,
                d.module,
                d.span,
                d.closure,
            )
        };
        self.dispatchers[i].built = self.types.len();
        let mut targets: Vec<Target<'a>> = Vec::new();
        let impls: Vec<_> = self
            .env
            .impls
            .iter()
            .filter(|imp| imp.iface.as_ref() == Some(&iface))
            .filter_map(|imp| imp.target.clone().map(|t| (t, imp.module, imp.decl)))
            .collect();
        let mut problem = None;
        for (target, imp_module, decl) in impls {
            let Some(meth) = decl.methods.iter().find(|x| x.decl.sig.name.name == method) else {
                continue;
            };
            if meth.external {
                problem = Some(self.unsupported(module, span, "an `extern` interface method"));
                continue;
            }
            let primitive = [checked::INT, checked::FLOAT, checked::BOOL, checked::STRING]
                .contains(&target.0.as_str())
                .then(|| self.box_type(&target.0).1);
            let instances: Vec<usize> = (0..self.types.len())
                .filter(
                    |t| matches!(&self.types[*t], ObjType::Data { def, .. } if *def == target.0),
                )
                .collect();
            for t in instances {
                let mut subst = Subst::new();
                if !decl.generics.is_empty() {
                    let own = self.data_substs.get(&t).cloned().unwrap_or_default();
                    let args = self
                        .env
                        .type_params(&target)
                        .iter()
                        .map(|p| p.subst(&own))
                        .collect();
                    let actual = CheckedTy::Named(target.clone(), args);
                    bind_params(
                        &self.env.lower(imp_module, &decl.target),
                        &actual,
                        &mut subst,
                    );
                }
                targets.push(Target {
                    ty: t,
                    module: imp_module,
                    sig: &meth.decl.sig,
                    body: &meth.decl.body,
                    subst,
                    primitive,
                });
            }
        }
        let mut cx = Cx::new(module);
        cx.ret = ret;
        let closure = cx.local(Ty::Obj(closure_ty));
        let mut ps = vec![closure];
        ps.extend(params.iter().map(|t| cx.local(*t)));
        let result = cx.local(ret);
        let recv = Operand::Local(ps[1]);
        let tid = cx.set(Ty::Int, Rvalue::TypeId(recv.clone()));
        let mut chain = vec![Stmt::Fail {
            message: vec![
                Part::Text(format!("no method `{method}` on ")),
                Part::Value(recv.clone(), params[0]),
            ],
            site: Site::applied(),
        }];
        let site = self.site(module, span);
        for target in targets.into_iter().rev() {
            let Target {
                ty: t,
                module: imp_module,
                sig,
                body,
                subst,
                primitive,
            } = target;
            let key = format!("{}#{method}{}#dispatched", t, subst_key(&subst));
            self.prologue = true;
            let self_ty = primitive.unwrap_or(Ty::Obj(t));
            let callee = self.lower_fn(key, imp_module, sig, body, Some(self_ty), subst);
            self.prologue = false;
            cx.callees.insert(callee);
            let (then, ()) = cx
                .nested(|cx| {
                    let mut args: Vec<Operand> =
                        ps[1..].iter().map(|l| Operand::Local(*l)).collect();
                    if let Some(inner) = primitive {
                        let field = Rvalue::Field {
                            obj: args[0].clone(),
                            ty: t,
                            variant: 0,
                            index: 0,
                        };
                        args[0] = cx.set(inner, field);
                    }
                    let r = cx.set(
                        ret,
                        Rvalue::Call {
                            func: callee,
                            args,
                            site: site.clone(),
                            back: Vec::new(),
                        },
                    );
                    cx.emit(Stmt::Return(r));
                    Ok(())
                })
                .unwrap_or_default();
            let is = cx.set(
                Ty::Bool,
                Rvalue::Binary {
                    op: Op::Eq,
                    ty: Ty::Int,
                    lhs: tid.clone(),
                    rhs: Operand::Int(t as i128),
                    site: site.clone(),
                },
            );
            chain = vec![Stmt::If {
                cond: is,
                then,
                els: chain,
            }];
        }
        for s in chain {
            cx.emit(s);
        }
        cx.emit(Stmt::Return(Operand::Local(result)));
        let body = cx.take();
        if let Some(u) = problem {
            self.failed.insert(func, u);
            return;
        }
        self.funcs[func] = Some(Func {
            name: format!("dispatch {method}"),
            params: ps,
            locals: cx.locals,
            ret,
            body,
            result,
            post: Vec::new(),
            outs: Vec::new(),
        });
        self.calls[func] = cx.callees;
    }

    /// `value.f(args)` where `f` is a record field holding a function.
    fn field_call(
        &mut self,
        cx: &mut Cx,
        e: &'a Expr,
        name: &'a Ident,
        args: &'a [Arg],
        recv: Operand,
        recv_ty: Ty,
    ) -> R<Operand> {
        let m = cx.module;
        let index = match recv_ty {
            Ty::Obj(t) => self.field_index(t, &name.name).map(|i| (t, i)),
            _ => None,
        };
        let Some((t, i)) = index else {
            return Err(self.unsupported(m, name.span, "this method"));
        };
        let f = cx.set(
            self.field_ty(t, 0, i),
            Rvalue::Field {
                obj: recv,
                ty: t,
                variant: 0,
                index: i,
            },
        );
        let ret = self.ty_of(cx, e)?;
        let values = self.args(cx, args)?;
        let site = self.site(m, e.span);
        let args = values.into_iter().map(|(_, v, _)| v).collect();
        self.call_closure(cx, f, args, ret, site)
    }

    /// The standard library's `extern` methods, once their checks have run.
    #[allow(clippy::too_many_arguments)]
    fn builtin(
        &mut self,
        cx: &mut Cx,
        e: &'a Expr,
        owner: &DefId,
        name: &str,
        args: Vec<Operand>,
        recv_ty: Ty,
        ret: Ty,
    ) -> R<Operand> {
        let m = cx.module;
        let rt = |op: RtOp, args: Vec<Operand>| Rvalue::Runtime { op, args };
        let recv = args[0].clone();
        let obj = |t: Ty| match t {
            Ty::Obj(n) => n,
            _ => usize::MAX,
        };
        let rv = match (owner.0.as_str(), name) {
            (checked::STRING, "len") => rt(RtOp::StrLen, args),
            (checked::STRING, "to_int") => rt(RtOp::StrToInt(obj(ret)), args),
            (checked::STRING, "chars") => rt(RtOp::StrChars(obj(ret)), args),
            (checked::STRING, "to_bytes") => rt(RtOp::StrToBytes, args),
            (checked::STRING, "to_float") => rt(RtOp::StrToFloat(obj(ret)), args),
            (checked::FLOAT, "to_int") => rt(RtOp::FloatToInt(obj(ret)), args),
            (checked::FLOAT, "to_bits") => rt(RtOp::FloatBits(0), args),
            (checked::FLOAT, "to_bits32") => rt(RtOp::FloatBits(2), args),
            (checked::FLOAT, f) if float_math(f).is_some() => {
                rt(RtOp::FloatMath(float_math(f).unwrap_or("sqrt")), args)
            }
            (checked::STRING, "codes") => rt(RtOp::StrCodes(obj(ret)), args),
            (checked::STRING, name) if text_native(name).is_some() => {
                let (runtime, builds_list) = text_native(name).unwrap_or(("", false));
                let list = builds_list.then(|| obj(ret));
                rt(
                    RtOp::Native {
                        name: runtime,
                        list,
                    },
                    args,
                )
            }
            (BYTES, "len") => rt(RtOp::BytesLen, args),
            (BYTES, "at") => rt(RtOp::BytesAt, args),
            (BYTES, "slice") => rt(RtOp::BytesSlice, args),
            (BYTES, "position") => rt(
                RtOp::Native {
                    name: "writ_bytes_position",
                    list: None,
                },
                args,
            ),
            (BYTES, "concat") => rt(RtOp::BytesConcat, args),
            (BYTES, "to_list") => rt(RtOp::BytesToList(obj(ret)), args),
            (BYTES, "to_text") => rt(RtOp::BytesToText(obj(ret)), args),
            (checked::INT, "to_string") => rt(RtOp::Display(Ty::Int), args),
            (checked::INT, "to_float") => rt(RtOp::IntToFloat, args),
            (checked::LIST, "len") => rt(RtOp::ListLen, args),
            (checked::LIST, "at") => rt(RtOp::ListAt, args),
            (checked::LIST, "push") => rt(RtOp::ListPush, args),
            (checked::LIST, "join") => rt(
                RtOp::Native {
                    name: "writ_list_join",
                    list: None,
                },
                args,
            ),
            (MAP, "get") => rt(RtOp::MapGet(obj(ret)), args),
            (MAP, "insert") => rt(RtOp::MapInsert, args),
            (MAP | SET, "remove") => rt(RtOp::MapRemove, args),
            (MAP | SET, "contains") => rt(RtOp::MapContains, args),
            (MAP | SET, "len") => rt(RtOp::MapLen, args),
            (MAP | SET, "keys" | "items") => rt(RtOp::MapColumn(0, obj(ret)), args),
            (MAP, "values") => rt(RtOp::MapColumn(1, obj(ret)), args),
            (SET, "insert") => rt(RtOp::SetInsert, args),
            (SET, "union") => rt(RtOp::SetCombine(0), args),
            (SET, "intersection") => rt(RtOp::SetCombine(1), args),
            (SET, "difference") => rt(RtOp::SetCombine(2), args),
            (SET, "is_subset") => rt(RtOp::SetIsSubset, args),
            (_, "hash") => rt(RtOp::Hash(recv_ty), args),
            (_, "to_data") => {
                let at = At {
                    module: m,
                    span: e.span,
                };
                let f = self.data_encoder(at, recv_ty)?;
                return Ok(self.call_derived(cx, f, vec![recv], ret, at));
            }
            (DATA_DEF, "decode" | "decode_text") => {
                let at = At {
                    module: m,
                    span: e.span,
                };
                let target = match self.checked_of(cx, e) {
                    Some(CheckedTy::Named(_, targs)) => targs.first().cloned(),
                    _ => None,
                };
                let Some(target) = target else {
                    return Err(self.unsupported(m, e.span, "`decode` into an unknown type"));
                };
                let t = self.ir_ty(m, e.span, &target)?;
                let f = self.data_decoder(at, t, &target, name == "decode_text")?;
                let path = Operand::Str(String::new());
                return Ok(self.call_derived(cx, f, vec![recv, path], ret, at));
            }
            (checked::INT, "zero") => return Ok(Operand::Int(0)),
            (checked::FLOAT, "zero") => return Ok(Operand::Float(0.0)),
            (_, "compare") => {
                let c = cx.set(Ty::Int, rt(RtOp::Compare(recv_ty), args));
                return self.ordering(cx, e, c, ret);
            }
            (checked::LIST, "first" | "last") => {
                return self.first(cx, e, recv, recv_ty, ret, name == "last");
            }
            (checked::LIST, "set") => rt(RtOp::ListSet, args),
            (checked::LIST, "remove_last") => rt(RtOp::ListRemoveLast, args),
            (checked::LIST, "map") => {
                let site = self.site(m, e.span);
                let out = cx.local(ret);
                cx.emit(Stmt::Set(
                    out,
                    Rvalue::Runtime {
                        op: RtOp::ListNew(obj(ret)),
                        args: Vec::new(),
                    },
                ));
                let item_ty = self.list_item(recv_ty).unwrap_or(Ty::Unit);
                let out_item = self.list_item(ret).unwrap_or(Ty::Unit);
                let g = args[1].clone();
                self.each(cx, recv, item_ty, &site.clone(), |this, cx, x| {
                    let y = this.call_closure(cx, g.clone(), vec![x], out_item, site.clone())?;
                    cx.emit(Stmt::Set(
                        out,
                        Rvalue::Runtime {
                            op: RtOp::ListPush,
                            args: vec![Operand::Local(out), y],
                        },
                    ));
                    Ok(())
                })?;
                return Ok(Operand::Local(out));
            }
            (checked::LIST, "fold") => {
                let site = self.site(m, e.span);
                let acc = cx.hold(ret, args[1].clone());
                let item_ty = self.list_item(recv_ty).unwrap_or(Ty::Unit);
                let g = args[2].clone();
                self.each(cx, recv, item_ty, &site.clone(), |this, cx, x| {
                    let args = vec![Operand::Local(acc), x];
                    let next = this.call_closure(cx, g.clone(), args, ret, site.clone())?;
                    cx.emit(Stmt::Set(acc, Rvalue::Use(next)));
                    Ok(())
                })?;
                return Ok(Operand::Local(acc));
            }
            (checked::OPTION | checked::RESULT, "is_some" | "is_ok" | "is_none" | "is_err") => {
                let tag = cx.set(Ty::Int, Rvalue::Tag(recv));
                let site = self.site(m, e.span);
                let want = i128::from(matches!(name, "is_none" | "is_err"));
                Rvalue::Binary {
                    op: Op::Eq,
                    ty: Ty::Int,
                    lhs: tag,
                    rhs: Operand::Int(want),
                    site,
                }
            }
            (checked::OPTION | checked::RESULT, "unwrap") => {
                let ty = obj(recv_ty);
                let tag = cx.set(Ty::Int, Rvalue::Tag(recv.clone()));
                let site = self.site(m, e.span);
                let ok = cx.set(
                    Ty::Bool,
                    Rvalue::Binary {
                        op: Op::Eq,
                        ty: Ty::Int,
                        lhs: tag,
                        rhs: Operand::Int(0),
                        site: site.clone(),
                    },
                );
                let message = vec![text("`unwrap` on "), Part::Value(recv.clone(), recv_ty)];
                self.check(cx, ok, message, site);
                if ret == Ty::Unit {
                    return Ok(Operand::Unit);
                }
                Rvalue::Field {
                    obj: recv,
                    ty,
                    variant: 0,
                    index: 0,
                }
            }
            (LOG, "emit") => rt(RtOp::LogEmit, args),
            (LOG, "entries") => rt(RtOp::LogEntries(obj(ret)), Vec::new()),
            (CONSOLE, "print") => rt(RtOp::ConsolePrint, args),
            (CONSOLE, "write") => rt(RtOp::ConsoleWrite, args),
            (CONSOLE, "error") => rt(RtOp::ConsoleError, args),
            (CONSOLE, "read_line") => rt(RtOp::ConsoleReadLine(obj(ret)), Vec::new()),
            (CONSOLE, "feed") => rt(RtOp::ConsoleFeed, args),
            (CONSOLE, "output") => rt(RtOp::ConsoleOutput, Vec::new()),
            (CONSOLE, "errors") => rt(RtOp::ConsoleErrors, Vec::new()),
            (ENV, "set") => rt(RtOp::EnvSet, args),
            (ENV, "set_args") => rt(RtOp::EnvSetArgs, args),
            (ENV, "args") => rt(RtOp::EnvArgs(obj(ret)), Vec::new()),
            (ENV, "get") => rt(RtOp::EnvGet(obj(ret)), args),
            (ENV, "only") => rt(RtOp::EnvOnly, args),
            (ENV, "vars") => rt(RtOp::EnvVars(obj(ret)), args),
            (CLOCK, "now") => rt(RtOp::ClockNow, Vec::new()),
            (CLOCK, "sleep") => rt(RtOp::ClockSleep, args),
            (NET, "get" | "post") => rt(
                RtOp::NetRequest {
                    post: name == "post",
                    res: obj(ret),
                },
                args,
            ),
            (NET, "stub") => rt(RtOp::NetStub, args),
            (
                NET,
                "lookup" | "open" | "transmit" | "take" | "sent_on" | "shut" | "script_peer"
                | "stub_lookup",
            ) => {
                let (func, returns) = net_socket_func(name);
                let raw = returns.then(|| obj(ret));
                rt(RtOp::NetSocket { func, raw }, args)
            }
            (PROCESS, "spawn") => rt(RtOp::ProcessSpawn(obj(ret)), args),
            (PROCESS, "stub") => rt(RtOp::ProcessStub, args),
            (PROCESS, "only") => rt(RtOp::EnvOnly, args),
            (LISTEN, "accept") => rt(RtOp::ListenAccept(obj(ret)), args),
            (LISTEN, "spread") => rt(
                RtOp::Native {
                    name: "writ_listen_spread",
                    list: None,
                },
                args,
            ),
            (LISTEN, "reply") => rt(RtOp::ListenReply, args),
            (LISTEN, "inject") => rt(RtOp::ListenInject, args),
            (LISTEN, "replies") => rt(RtOp::ListenReplies(obj(ret)), Vec::new()),
            (DB_WRITE, "read_only") => Rvalue::Use(recv),
            (SQL, "connect") => rt(RtOp::SqlConnect, args),
            // A database handle is its path, as the runtime keys connections by path.
            (SQL, "handle") => Rvalue::Use(args[1].clone()),
            (SQL_DB, "read_only") => Rvalue::Use(recv),
            (SQL_DB | SQL_READ, "run") => rt(
                RtOp::SqlRun {
                    raw: obj(ret),
                    read_only: owner.0 == SQL_READ,
                },
                args,
            ),
            (DB_READ, "load") => rt(RtOp::DbLoad(obj(ret)), args),
            (DB_READ, "all") => rt(RtOp::DbAll(obj(ret)), args),
            (DB_WRITE, "store") => rt(RtOp::DbStore, args),
            (DB_WRITE, "erase") => rt(RtOp::DbErase, args),
            (FS | FS_READ, "read") => rt(RtOp::FsRead(obj(ret)), args),
            (FS | FS_READ, "read_bytes") => rt(RtOp::FsReadBytes(obj(ret)), args),
            (FS, "write") => rt(RtOp::FsWrite(obj(ret)), args),
            (FS | FS_READ, "list") => rt(RtOp::FsList(obj(ret)), args),
            (FS, "remove") => rt(RtOp::FsRemove(obj(ret)), args),
            (FS, "read_only") => Rvalue::Use(recv),
            (FS | FS_READ, "within") => {
                let inside = cx.set(
                    Ty::Bool,
                    Rvalue::Runtime {
                        op: RtOp::FsInside,
                        args: args.clone(),
                    },
                );
                let message = vec![
                    text("`within` cannot leave its directory: "),
                    Part::Value(args[1].clone(), Ty::Str),
                ];
                let site = self.site(m, e.span);
                self.check(cx, inside, message, site);
                rt(RtOp::FsWithin, args)
            }
            (RANDOM, "int") => rt(RtOp::RandomInt, args),
            _ => {
                let what = format!("the built-in method `{}.{name}`", short(&owner.0));
                return Err(self.unsupported(m, e.span, &what));
            }
        };
        Ok(cx.set(ret, rv))
    }

    /// `list.first()`, or `list.last()` when `last`: `Some` of the item, or `None`.
    #[allow(clippy::too_many_arguments)]
    fn first(
        &mut self,
        cx: &mut Cx,
        e: &Expr,
        list: Operand,
        list_ty: Ty,
        ret: Ty,
        last: bool,
    ) -> R<Operand> {
        let Ty::Obj(opt) = ret else {
            return Err(self.unsupported(cx.module, e.span, "`first` here"));
        };
        let site = self.site(cx.module, e.span);
        let item_ty = self.list_item(list_ty).unwrap_or(Ty::Unit);
        let res = cx.local(ret);
        let n = cx.set(
            Ty::Int,
            Rvalue::Runtime {
                op: RtOp::ListLen,
                args: vec![list.clone()],
            },
        );
        let any = cx.set(
            Ty::Bool,
            Rvalue::Binary {
                op: Op::Gt,
                ty: Ty::Int,
                lhs: n.clone(),
                rhs: Operand::Int(0),
                site: site.clone(),
            },
        );
        let (then, ()) = cx.nested(|cx| {
            let at = if last {
                cx.set(
                    Ty::Int,
                    Rvalue::Binary {
                        op: Op::Sub,
                        ty: Ty::Int,
                        lhs: n,
                        rhs: Operand::Int(1),
                        site,
                    },
                )
            } else {
                Operand::Int(0)
            };
            let x = cx.set(
                item_ty,
                Rvalue::Runtime {
                    op: RtOp::ListAt,
                    args: vec![list, at],
                },
            );
            cx.emit(Stmt::Set(
                res,
                Rvalue::New {
                    ty: opt,
                    variant: 0,
                    fields: vec![x],
                },
            ));
            Ok(())
        })?;
        let els = vec![Stmt::Set(
            res,
            Rvalue::New {
                ty: opt,
                variant: 1,
                fields: Vec::new(),
            },
        )];
        cx.emit(Stmt::If {
            cond: any,
            then,
            els,
        });
        Ok(Operand::Local(res))
    }

    /// The refinement predicates `sorted` and `nonempty`, inline.
    fn predicate(&mut self, cx: &mut Cx, def: &DefId, list: Operand, span: Span) -> R<Operand> {
        let site = self.site(cx.module, span);
        let n = cx.set(
            Ty::Int,
            Rvalue::Runtime {
                op: RtOp::ListLen,
                args: vec![list.clone()],
            },
        );
        if def.0 == NONEMPTY {
            return Ok(cx.set(
                Ty::Bool,
                Rvalue::Binary {
                    op: Op::Gt,
                    ty: Ty::Int,
                    lhs: n,
                    rhs: Operand::Int(0),
                    site,
                },
            ));
        }
        let res = cx.hold(Ty::Bool, Operand::Bool(true));
        let i = cx.hold(Ty::Int, Operand::Int(1));
        let at = |k: Operand| Rvalue::Runtime {
            op: RtOp::ListAt,
            args: vec![list.clone(), k],
        };
        let (body, ()) = cx.nested(|cx| {
            let more = cx.set(
                Ty::Bool,
                Rvalue::Binary {
                    op: Op::Lt,
                    ty: Ty::Int,
                    lhs: Operand::Local(i),
                    rhs: n.clone(),
                    site: site.clone(),
                },
            );
            cx.emit(Stmt::If {
                cond: more,
                then: Vec::new(),
                els: vec![Stmt::Break],
            });
            let before = cx.set(
                Ty::Int,
                Rvalue::Binary {
                    op: Op::Sub,
                    ty: Ty::Int,
                    lhs: Operand::Local(i),
                    rhs: Operand::Int(1),
                    site: site.clone(),
                },
            );
            let a = cx.set(Ty::Int, at(before));
            let b = cx.set(Ty::Int, at(Operand::Local(i)));
            let le = cx.set(
                Ty::Bool,
                Rvalue::Binary {
                    op: Op::Le,
                    ty: Ty::Int,
                    lhs: a,
                    rhs: b,
                    site: site.clone(),
                },
            );
            cx.emit(Stmt::If {
                cond: le,
                then: Vec::new(),
                els: vec![
                    Stmt::Set(res, Rvalue::Use(Operand::Bool(false))),
                    Stmt::Break,
                ],
            });
            Ok(())
        })?;
        let step = vec![Stmt::Set(
            i,
            Rvalue::Binary {
                op: Op::Add,
                ty: Ty::Int,
                lhs: Operand::Local(i),
                rhs: Operand::Int(1),
                site,
            },
        )];
        cx.emit(Stmt::Loop { body, step });
        Ok(Operand::Local(res))
    }

    /// Calls `def` with evaluated arguments: checks the parameters'
    /// refinements and the preconditions here, blaming the call at `span`.
    fn call_fn(
        &mut self,
        cx: &mut Cx,
        def: &DefId,
        (values, arg_exprs): (Vec<ArgValue>, &'a [Arg]),
        span: Span,
        ret: Ty,
        subst: Subst,
    ) -> R<Operand> {
        let m = cx.module;
        let Some(Item::Fn { module: cm, sig }) = self.env.items.get(def) else {
            return Err(self.unsupported(m, span, "a call of something other than a function"));
        };
        let (cm, sig) = (*cm, *sig);
        if def.0 == "std.prelude::num_zero" {
            return Ok(match ret {
                Ty::Float => Operand::Float(0.0),
                _ => Operand::Int(0),
            });
        }
        if def.0 == FAIL {
            let Some((_, message, _)) = values.into_iter().next() else {
                return Err(self.unsupported(m, span, "`fail` without a message"));
            };
            let site = self.site(m, span);
            cx.emit(Stmt::Fail {
                message: vec![Part::Value(message, Ty::Str)],
                site,
            });
            // Never read: the failure above stops the program.
            return Ok(Operand::Local(cx.local(ret)));
        }
        if [SORTED, NONEMPTY].contains(&def.0.as_str()) {
            let bound = self.checks(cx, cm, sig, None, values, span, subst)?;
            let list = bound
                .first()
                .map(|l| Operand::Local(*l))
                .ok_or_else(|| self.unsupported(m, span, "a predicate without its list"))?;
            return self.predicate(cx, def, list, span);
        }
        let func = self.function(def, Some((m, span)), &subst)?;
        cx.callees.insert(func);
        let bound = self.checks(cx, cm, sig, None, values, span, subst)?;
        let site = self.site(m, span);
        let mut back = Vec::new();
        let places = self.var_places(sig, arg_exprs, &bound, cx, &mut back);
        let args = bound.into_iter().map(Operand::Local).collect();
        let r = cx.set(
            ret,
            Rvalue::Call {
                func,
                args,
                site,
                back: back.clone(),
            },
        );
        for (place, l) in places.into_iter().zip(back) {
            self.assign(cx, place, Operand::Local(l))?;
        }
        Ok(r)
    }

    /// Binds a call's arguments to the callee's parameters, then checks the
    /// parameters' refinements and the preconditions unless they were
    /// proved, as the interpreter does before a call. Returns the argument
    /// locals in parameter order.
    #[allow(clippy::too_many_arguments)]
    fn checks(
        &mut self,
        cx: &mut Cx,
        cm: usize,
        sig: &'a FnSig,
        recv: Option<Local>,
        values: Vec<(Option<String>, Operand, Ty)>,
        span: Span,
        subst: HashMap<String, CheckedTy>,
    ) -> R<Vec<Local>> {
        let m = cx.module;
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
        let saved_subst = std::mem::replace(&mut cx.subst, subst);
        if let Some(r) = recv
            && let Some(Param::SelfParam(s) | Param::VarSelf(s)) =
                sig.params.iter().find(|p| p.is_self())
        {
            let key = (cm, format!("local:{}", s.lo));
            saved.push((key.clone(), cx.names.insert(key, r)));
        }
        let mut positional = 0..named.len();
        let mut outcome = Ok(());
        for (label, v, ty) in values {
            let slot = match &label {
                Some(l) => named.iter().position(|(n, _)| n.name == *l),
                None => positional.next(),
            };
            let Some(slot) = slot else {
                outcome = Err(self.unsupported(m, span, "an argument without a parameter"));
                break;
            };
            let (pname, pty) = named[slot];
            let l = cx.hold(ty, v);
            bound[slot] = Some(l);
            let key = (cm, format!("local:{}", pname.span.lo));
            saved.push((key.clone(), cx.names.insert(key, l)));
            if checked {
                let what = format!("`{}`", pname.name);
                let subject = Operand::Local(l);
                let r = self.refinement(cx, cm, pty, subject, ty, &what, Some((m, span)));
                if let Err(u) = r {
                    outcome = Err(u);
                    break;
                }
            }
        }
        if outcome.is_ok() && checked {
            outcome = self.requires(cx, cm, sig, m, span);
        }
        let recursive = cx
            .this
            .filter(|(p, _)| std::ptr::eq(*p, sig))
            .map(|(_, l)| l);
        if let (true, true, Some(d), Some(before)) =
            (outcome.is_ok(), checked, &sig.decreases, recursive)
        {
            outcome = self.decrease(cx, cm, sig, d, before, (m, span));
        }
        for (key, old) in saved.into_iter().rev() {
            match old {
                Some(l) => cx.names.insert(key, l),
                None => cx.names.remove(&key),
            };
        }
        cx.subst = saved_subst;
        outcome?;
        bound
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| self.unsupported(m, span, "a call with a missing argument"))
    }

    /// A function used as a value checks its parameters' refinements and its
    /// `requires` itself, blaming whichever call applies it.
    fn prologue_checks(
        &mut self,
        cx: &mut Cx,
        module: usize,
        sig: &'a FnSig,
        params: &[Local],
    ) -> R<()> {
        let named = sig
            .params
            .iter()
            .filter(|p| matches!(p, Param::Named { .. }))
            .count();
        let values = params[params.len() - named..]
            .iter()
            .map(|l| (None, Operand::Local(*l), cx.locals[*l]))
            .collect();
        let span = sig.name.span;
        let subst = cx.subst.clone();
        let (mut stmts, _) =
            cx.nested(|cx| self.checks(cx, module, sig, None, values, span, subst))?;
        let blamed = self.site(module, span);
        retarget(&mut stmts, &blamed);
        for s in stmts {
            cx.emit(s);
        }
        Ok(())
    }

    /// A recursive call must give a measure below its caller's (blamed on the call).
    fn decrease(
        &mut self,
        cx: &mut Cx,
        cm: usize,
        sig: &'a FnSig,
        d: &'a Expr,
        before: Local,
        (m, span): (usize, Span),
    ) -> R<()> {
        let saved = std::mem::replace(&mut cx.module, cm);
        let now = self.expr(cx, d);
        cx.module = saved;
        let now = now?;
        let site = self.site(m, span);
        let lower = self.compare(
            cx,
            Op::Lt,
            Ty::Int,
            now.clone(),
            Operand::Local(before),
            site.clone(),
        )?;
        let message = vec![
            Part::Text(format!(
                "`{}` must decrease `{}`: it was ",
                sig.name.name,
                self.src(cm, d.span)
            )),
            Part::Value(Operand::Local(before), Ty::Int),
            Part::Text(" and this call gives ".to_string()),
            Part::Value(now, Ty::Int),
        ];
        self.check(cx, lower, message, site);
        Ok(())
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

/// Rewrites call targets after unused functions are dropped.
fn renumber(stmts: &mut [Stmt], index: &HashMap<usize, usize>) {
    for s in stmts {
        match s {
            Stmt::Set(_, Rvalue::Call { func, .. } | Rvalue::Closure { func, .. }) => {
                *func = index[func];
            }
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

// ------------------------------------------------------------ documents (D126)

const DATA_DEF: &str = "std.data::Data";
const ENTRY_DEF: &str = "std.data::Data::Entry";
const DATA_ERROR_DEF: &str = "std.data::Data::Error";
const D_NULL: usize = 0;
const D_BOOL: usize = 1;
const D_INT: usize = 2;
const D_FLOAT: usize = 3;
const D_TEXT: usize = 4;
const D_BYTES: usize = 5;
const D_LIST: usize = 6;
const D_TABLE: usize = 7;
const D_TIME: usize = 8;
/// `Time.DateTime`, which documents hold as `Data.Time`.
const DATETIME_DEF: &str = "std.time::Time::DateTime";

/// The heap types of documents: `Data`, `Data.Entry`, their lists, `Data.Error`.
#[derive(Clone, Copy)]
struct DocTypes {
    data: usize,
    entry: usize,
    items: usize,
    entries: usize,
    error: usize,
}

/// Where conversion code is generated from: the module and span to blame.
#[derive(Clone, Copy)]
struct At {
    module: usize,
    span: Span,
}

/// Replaces every `Fail` in `stmts`, nested ones included, with `with`.
fn rewrite_fails(stmts: Vec<Stmt>, with: &[Stmt]) -> Vec<Stmt> {
    let mut out = Vec::new();
    for s in stmts {
        match s {
            Stmt::Fail { .. } => out.extend(with.iter().cloned()),
            Stmt::If { cond, then, els } => out.push(Stmt::If {
                cond,
                then: rewrite_fails(then, with),
                els: rewrite_fails(els, with),
            }),
            Stmt::Loop { body, step } => out.push(Stmt::Loop {
                body: rewrite_fails(body, with),
                step: rewrite_fails(step, with),
            }),
            other => out.push(other),
        }
    }
    out
}

impl<'e, 'a> Lowering<'e, 'a> {
    fn doc_types(&mut self, at: At) -> R<DocTypes> {
        let obj = |this: &mut Self, id: &str| -> R<usize> {
            match this.ir_ty(
                at.module,
                at.span,
                &CheckedTy::Named(DefId(id.to_string()), Vec::new()),
            )? {
                Ty::Obj(t) => Ok(t),
                _ => Err(this.unsupported(at.module, at.span, "documents")),
            }
        };
        let data = obj(self, DATA_DEF)?;
        let entry = obj(self, ENTRY_DEF)?;
        let error = obj(self, DATA_ERROR_DEF)?;
        let (Ty::Obj(items), Ty::Obj(entries)) = (
            self.field_ty(data, D_LIST, 0),
            self.field_ty(data, D_TABLE, 0),
        ) else {
            return Err(self.unsupported(at.module, at.span, "documents"));
        };
        Ok(DocTypes {
            data,
            entry,
            items,
            entries,
            error,
        })
    }

    /// A generated function, lowered once per key; `build` must end every
    /// path with a `Return`.
    fn derived_fn(
        &mut self,
        key: String,
        module: usize,
        params: &[Ty],
        ret: Ty,
        build: impl FnOnce(&mut Self, &mut Cx, &[Local]) -> R<()>,
    ) -> usize {
        if let Some(&i) = self.by_key.get(&key) {
            return i;
        }
        let index = self.funcs.len();
        self.funcs.push(None);
        self.calls.push(HashSet::new());
        self.by_key.insert(key.clone(), index);
        let mut cx = Cx::new(module);
        cx.ret = ret;
        let ps: Vec<Local> = params.iter().map(|t| cx.local(*t)).collect();
        let result = cx.local(ret);
        match build(self, &mut cx, &ps) {
            Ok(()) => {
                let body = cx.take();
                self.funcs[index] = Some(Func {
                    name: key.split('#').next().unwrap_or("derived").to_string(),
                    params: ps,
                    locals: cx.locals,
                    ret,
                    body,
                    result,
                    post: Vec::new(),
                    outs: Vec::new(),
                });
                self.calls[index] = cx.callees;
            }
            Err(u) => {
                self.failed.insert(index, u);
            }
        }
        index
    }

    fn call_derived(
        &mut self,
        cx: &mut Cx,
        func: usize,
        args: Vec<Operand>,
        ret: Ty,
        at: At,
    ) -> Operand {
        cx.callees.insert(func);
        let site = self.site(at.module, at.span);
        cx.set(
            ret,
            Rvalue::Call {
                func,
                args,
                site,
                back: Vec::new(),
            },
        )
    }

    fn is_option(&self, t: Ty) -> bool {
        matches!(t, Ty::Obj(o) if matches!(&self.types[o], ObjType::Data { def, .. } if def == checked::OPTION))
    }

    fn int_eq(&mut self, cx: &mut Cx, a: Operand, b: Operand, at: At) -> Operand {
        let site = self.site(at.module, at.span);
        cx.set(
            Ty::Bool,
            Rvalue::Binary {
                op: Op::Eq,
                ty: Ty::Int,
                lhs: a,
                rhs: b,
                site,
            },
        )
    }

    fn concat(&mut self, cx: &mut Cx, parts: Vec<Operand>, at: At) -> Operand {
        let site = self.site(at.module, at.span);
        let mut out = Operand::Str(String::new());
        for p in parts {
            out = cx.set(
                Ty::Str,
                Rvalue::Binary {
                    op: Op::Add,
                    ty: Ty::Str,
                    lhs: out,
                    rhs: p,
                    site: site.clone(),
                },
            );
        }
        out
    }

    /// `path.key`, or `key` at the root, as the interpreter joins them.
    fn join_path(&mut self, cx: &mut Cx, path: Operand, key: Operand, at: At) -> R<Operand> {
        let res = cx.local(Ty::Str);
        let site = self.site(at.module, at.span);
        let root = cx.set(
            Ty::Bool,
            Rvalue::Binary {
                op: Op::Eq,
                ty: Ty::Str,
                lhs: path.clone(),
                rhs: Operand::Str(String::new()),
                site,
            },
        );
        let (els, ()) = cx.nested(|cx| {
            let joined = self.concat(
                cx,
                vec![path, Operand::Str(".".to_string()), key.clone()],
                at,
            );
            cx.emit(Stmt::Set(res, Rvalue::Use(joined)));
            Ok(())
        })?;
        cx.emit(Stmt::If {
            cond: root,
            then: vec![Stmt::Set(res, Rvalue::Use(key))],
            els,
        });
        Ok(Operand::Local(res))
    }

    /// `x.to_data()` for a value of IR type `t` (D126).
    fn data_encoder(&mut self, at: At, t: Ty) -> R<usize> {
        let doc = self.doc_types(at)?;
        let key = format!("to_data#{t:?}");
        Ok(
            self.derived_fn(key, at.module, &[t], Ty::Obj(doc.data), |this, cx, ps| {
                let out = this.encode_body(cx, doc, t, Operand::Local(ps[0]), at)?;
                cx.emit(Stmt::Return(out));
                Ok(())
            }),
        )
    }

    fn new_doc(cx: &mut Cx, doc: DocTypes, variant: usize, fields: Vec<Operand>) -> Operand {
        cx.set(
            Ty::Obj(doc.data),
            Rvalue::New {
                ty: doc.data,
                variant,
                fields,
            },
        )
    }

    fn new_entry(cx: &mut Cx, doc: DocTypes, key: Operand, value: Operand) -> Operand {
        cx.set(
            Ty::Obj(doc.entry),
            Rvalue::New {
                ty: doc.entry,
                variant: 0,
                fields: vec![key, value],
            },
        )
    }

    fn push_onto(cx: &mut Cx, list: Local, item: Operand) {
        cx.emit(Stmt::Set(
            list,
            Rvalue::Runtime {
                op: RtOp::ListPush,
                args: vec![Operand::Local(list), item],
            },
        ));
    }

    fn encode_body(&mut self, cx: &mut Cx, doc: DocTypes, t: Ty, v: Operand, at: At) -> R<Operand> {
        let dty = Ty::Obj(doc.data);
        let site = self.site(at.module, at.span);
        let scalar = match t {
            Ty::Obj(o) if matches!(&self.types[o], ObjType::Data { def, .. } if def == DATETIME_DEF) => {
                Some(D_TIME)
            }
            Ty::Int => Some(D_INT),
            Ty::Float => Some(D_FLOAT),
            Ty::Bool => Some(D_BOOL),
            Ty::Str => Some(D_TEXT),
            Ty::Unit => return Ok(Self::new_doc(cx, doc, D_NULL, Vec::new())),
            Ty::Obj(o) if self.types[o] == ObjType::Bytes => Some(D_BYTES),
            Ty::Obj(_) => None,
        };
        if let Some(variant) = scalar {
            return Ok(Self::new_doc(cx, doc, variant, vec![v]));
        }
        let Ty::Obj(o) = t else {
            return Err(self.unsupported(at.module, at.span, "this value as a document"));
        };
        match self.types[o].clone() {
            ObjType::List { item } | ObjType::Set { item } => {
                let list = if matches!(self.types[o], ObjType::Set { .. }) {
                    let lt = self.list_of(item);
                    cx.set(
                        Ty::Obj(lt),
                        Rvalue::Runtime {
                            op: RtOp::MapColumn(0, lt),
                            args: vec![v],
                        },
                    )
                } else {
                    v
                };
                let out = cx.local(Ty::Obj(doc.items));
                cx.emit(Stmt::Set(
                    out,
                    Rvalue::Runtime {
                        op: RtOp::ListNew(doc.items),
                        args: Vec::new(),
                    },
                ));
                let f = self.data_encoder(at, item)?;
                self.each(cx, list, item, &site, |this, cx, x| {
                    let y = this.call_derived(cx, f, vec![x], dty, at);
                    Self::push_onto(cx, out, y);
                    Ok(())
                })?;
                Ok(Self::new_doc(cx, doc, D_LIST, vec![Operand::Local(out)]))
            }
            ObjType::Map { key, value } => {
                let (kl, vl) = (self.list_of(key), self.list_of(value));
                let column = |which: i64, l: usize| Rvalue::Runtime {
                    op: RtOp::MapColumn(which, l),
                    args: vec![v.clone()],
                };
                let keys = cx.set(Ty::Obj(kl), column(0, kl));
                let values = cx.set(Ty::Obj(vl), column(1, vl));
                let (fk, fv) = (self.data_encoder(at, key)?, self.data_encoder(at, value)?);
                let res = cx.local(dty);
                let i = cx.hold(Ty::Int, Operand::Int(0));
                let value_at = |cx: &mut Cx| {
                    cx.set(
                        value,
                        Rvalue::Runtime {
                            op: RtOp::ListAt,
                            args: vec![values.clone(), Operand::Local(i)],
                        },
                    )
                };
                let step = |this: &mut Self, cx: &mut Cx| {
                    let site = this.site(at.module, at.span);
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
                };
                let table = |this: &mut Self, cx: &mut Cx| -> R<()> {
                    let out = cx.local(Ty::Obj(doc.entries));
                    cx.emit(Stmt::Set(
                        out,
                        Rvalue::Runtime {
                            op: RtOp::ListNew(doc.entries),
                            args: Vec::new(),
                        },
                    ));
                    if key == Ty::Str {
                        this.each(cx, keys.clone(), key, &site, |this, cx, k| {
                            let x = value_at(cx);
                            let y = this.call_derived(cx, fv, vec![x], dty, at);
                            let e = Self::new_entry(cx, doc, k, y);
                            Self::push_onto(cx, out, e);
                            step(this, cx);
                            Ok(())
                        })?;
                    }
                    let t = Self::new_doc(cx, doc, D_TABLE, vec![Operand::Local(out)]);
                    cx.emit(Stmt::Set(res, Rvalue::Use(t)));
                    Ok(())
                };
                if key == Ty::Str {
                    table(self, cx)?;
                    return Ok(Operand::Local(res));
                }
                // Other keys: pairs, but an empty map is an empty table, as
                // when the interpreter finds no key that is not text.
                let n = cx.set(
                    Ty::Int,
                    Rvalue::Runtime {
                        op: RtOp::MapLen,
                        args: vec![v.clone()],
                    },
                );
                let empty = self.int_eq(cx, n, Operand::Int(0), at);
                let (then, ()) = cx.nested(|cx| table(self, cx))?;
                let (els, ()) = cx.nested(|cx| {
                    let out = cx.local(Ty::Obj(doc.items));
                    cx.emit(Stmt::Set(
                        out,
                        Rvalue::Runtime {
                            op: RtOp::ListNew(doc.items),
                            args: Vec::new(),
                        },
                    ));
                    self.each(cx, keys.clone(), key, &site, |this, cx, k| {
                        let x = value_at(cx);
                        let kd = this.call_derived(cx, fk, vec![k], dty, at);
                        let vd = this.call_derived(cx, fv, vec![x], dty, at);
                        let pair = cx.local(Ty::Obj(doc.items));
                        cx.emit(Stmt::Set(
                            pair,
                            Rvalue::Runtime {
                                op: RtOp::ListNew(doc.items),
                                args: Vec::new(),
                            },
                        ));
                        Self::push_onto(cx, pair, kd);
                        Self::push_onto(cx, pair, vd);
                        let p = Self::new_doc(cx, doc, D_LIST, vec![Operand::Local(pair)]);
                        Self::push_onto(cx, out, p);
                        step(this, cx);
                        Ok(())
                    })?;
                    let l = Self::new_doc(cx, doc, D_LIST, vec![Operand::Local(out)]);
                    cx.emit(Stmt::Set(res, Rvalue::Use(l)));
                    Ok(())
                })?;
                cx.emit(Stmt::If {
                    cond: empty,
                    then,
                    els,
                });
                Ok(Operand::Local(res))
            }
            ObjType::Data { def, .. } if def == DATA_DEF => Ok(v),
            ObjType::Data { def, .. } if def == checked::OPTION => {
                let res = cx.local(dty);
                let tag = cx.set(Ty::Int, Rvalue::Tag(v.clone()));
                let some = self.int_eq(cx, tag, Operand::Int(0), at);
                let pt = self.field_ty(o, 0, 0);
                let f = self.data_encoder(at, pt)?;
                let (then, ()) = cx.nested(|cx| {
                    let x = cx.set(
                        pt,
                        Rvalue::Field {
                            obj: v.clone(),
                            ty: o,
                            variant: 0,
                            index: 0,
                        },
                    );
                    let y = self.call_derived(cx, f, vec![x], dty, at);
                    cx.emit(Stmt::Set(res, Rvalue::Use(y)));
                    Ok(())
                })?;
                let (els, ()) = cx.nested(|cx| {
                    let n = Self::new_doc(cx, doc, D_NULL, Vec::new());
                    cx.emit(Stmt::Set(res, Rvalue::Use(n)));
                    Ok(())
                })?;
                cx.emit(Stmt::If {
                    cond: some,
                    then,
                    els,
                });
                Ok(Operand::Local(res))
            }
            ObjType::Data {
                def,
                record,
                variants,
                ..
            } => {
                let names = self.field_names(&DefId(def.clone()));
                if record {
                    let table =
                        self.fields_table(cx, doc, o, 0, &variants[0].fields, &names[0], v, at)?;
                    return Ok(Self::new_doc(cx, doc, D_TABLE, vec![table]));
                }
                let res = cx.local(dty);
                let tag = cx.set(Ty::Int, Rvalue::Tag(v.clone()));
                for (vi, variant) in variants.iter().enumerate() {
                    let is = self.int_eq(cx, tag.clone(), Operand::Int(vi as i128), at);
                    let positional = variant.fields.len() == 1 && variant.fields[0].0 == "0";
                    let (then, ()) = cx.nested(|cx| {
                        let name = Operand::Str(variant.name.clone());
                        let out = if variant.fields.is_empty() {
                            Self::new_doc(cx, doc, D_TEXT, vec![name])
                        } else {
                            let inner = if positional {
                                let pt = variant.fields[0].1;
                                let x = cx.set(
                                    pt,
                                    Rvalue::Field {
                                        obj: v.clone(),
                                        ty: o,
                                        variant: vi,
                                        index: 0,
                                    },
                                );
                                let f = self.data_encoder(at, pt)?;
                                self.call_derived(cx, f, vec![x], dty, at)
                            } else {
                                let table = self.fields_table(
                                    cx,
                                    doc,
                                    o,
                                    vi,
                                    &variant.fields,
                                    &names[vi],
                                    v.clone(),
                                    at,
                                )?;
                                Self::new_doc(cx, doc, D_TABLE, vec![table])
                            };
                            let e = Self::new_entry(cx, doc, name, inner);
                            let list = cx.local(Ty::Obj(doc.entries));
                            cx.emit(Stmt::Set(
                                list,
                                Rvalue::Runtime {
                                    op: RtOp::ListNew(doc.entries),
                                    args: Vec::new(),
                                },
                            ));
                            Self::push_onto(cx, list, e);
                            Self::new_doc(cx, doc, D_TABLE, vec![Operand::Local(list)])
                        };
                        cx.emit(Stmt::Set(res, Rvalue::Use(out)));
                        Ok(())
                    })?;
                    cx.emit(Stmt::If {
                        cond: is,
                        then,
                        els: Vec::new(),
                    });
                }
                Ok(Operand::Local(res))
            }
            _ => Err(self.unsupported(at.module, at.span, "this value as a document")),
        }
    }

    /// The document names of each variant's fields (a record has one variant).
    fn field_names(&self, def: &DefId) -> Vec<Vec<String>> {
        let names = |fields: &[FieldDecl]| -> Vec<String> {
            fields.iter().map(crate::interp::document_name).collect()
        };
        match self.env.items.get(def) {
            Some(Item::Record { decl, .. }) => vec![names(&decl.fields)],
            Some(Item::Enum { decl, .. }) => decl
                .variants
                .iter()
                .map(|v| match &v.payload {
                    VariantPayload::Fields(fs) => names(fs),
                    _ => Vec::new(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The entries of a record's or variant's fields, `None` fields left out.
    #[allow(clippy::too_many_arguments)]
    fn fields_table(
        &mut self,
        cx: &mut Cx,
        doc: DocTypes,
        o: usize,
        variant: usize,
        fields: &[(String, Ty)],
        names: &[String],
        v: Operand,
        at: At,
    ) -> R<Operand> {
        let dty = Ty::Obj(doc.data);
        let out = cx.local(Ty::Obj(doc.entries));
        cx.emit(Stmt::Set(
            out,
            Rvalue::Runtime {
                op: RtOp::ListNew(doc.entries),
                args: Vec::new(),
            },
        ));
        for (i, (fname, fty)) in fields.iter().enumerate() {
            let key = Operand::Str(names.get(i).cloned().unwrap_or_else(|| fname.clone()));
            let x = cx.set(
                *fty,
                Rvalue::Field {
                    obj: v.clone(),
                    ty: o,
                    variant,
                    index: i,
                },
            );
            let f = self.data_encoder(at, *fty)?;
            if self.is_option(*fty) {
                let tag = cx.set(Ty::Int, Rvalue::Tag(x.clone()));
                let some = self.int_eq(cx, tag, Operand::Int(0), at);
                let (then, ()) = cx.nested(|cx| {
                    let y = self.call_derived(cx, f, vec![x], dty, at);
                    let e = Self::new_entry(cx, doc, key, y);
                    Self::push_onto(cx, out, e);
                    Ok(())
                })?;
                cx.emit(Stmt::If {
                    cond: some,
                    then,
                    els: Vec::new(),
                });
            } else {
                let y = self.call_derived(cx, f, vec![x], dty, at);
                let e = Self::new_entry(cx, doc, key, y);
                Self::push_onto(cx, out, e);
            }
        }
        Ok(Operand::Local(out))
    }
}

/// The function being generated for `from_data`: its result type and the
/// document and path it was given.
#[derive(Clone)]
struct Decoding {
    doc: DocTypes,
    res: usize,
    d: Operand,
    path: Operand,
    at: At,
    /// `decode_text`: text also decodes into `Int`, `Float` and `Bool`.
    text: bool,
}

impl<'e, 'a> Lowering<'e, 'a> {
    /// `data.decode()` into the type `checked` (IR type `t`): a function
    /// `(Data, path) -> Result<T, Data.Error>` (D126).
    fn data_decoder(&mut self, at: At, t: Ty, checked: &CheckedTy, text: bool) -> R<usize> {
        let doc = self.doc_types(at)?;
        let error_ty = CheckedTy::Named(DefId(DATA_ERROR_DEF.to_string()), Vec::new());
        let res_checked = CheckedTy::Named(
            DefId(checked::RESULT.to_string()),
            vec![checked.clone(), error_ty],
        );
        let Ty::Obj(res) = self.ir_ty(at.module, at.span, &res_checked)? else {
            return Err(self.unsupported(at.module, at.span, "decoding here"));
        };
        let key = format!("from_data#{}{checked:?}", if text { "text#" } else { "" });
        let checked = checked.clone();
        let params = [Ty::Obj(doc.data), Ty::Str];
        Ok(
            self.derived_fn(key, at.module, &params, Ty::Obj(res), |this, cx, ps| {
                let dec = Decoding {
                    doc,
                    res,
                    d: Operand::Local(ps[0]),
                    path: Operand::Local(ps[1]),
                    at,
                    text,
                };
                let v = this.decode_body(cx, &dec, t, &checked)?;
                let ok = cx.set(
                    Ty::Obj(res),
                    Rvalue::New {
                        ty: res,
                        variant: 0,
                        fields: vec![v],
                    },
                );
                cx.emit(Stmt::Return(ok));
                Ok(())
            }),
        )
    }

    /// Returns `Err(Data.Error { path, expected, found })`.
    fn doc_fail(cx: &mut Cx, dec: &Decoding, path: Operand, expected: Operand, found: Operand) {
        let e = cx.set(
            Ty::Obj(dec.doc.error),
            Rvalue::New {
                ty: dec.doc.error,
                variant: 0,
                fields: vec![path, expected, found],
            },
        );
        let r = cx.set(
            Ty::Obj(dec.res),
            Rvalue::New {
                ty: dec.res,
                variant: 1,
                fields: vec![e],
            },
        );
        cx.emit(Stmt::Return(r));
    }

    fn describe_doc(cx: &mut Cx, d: Operand) -> Operand {
        cx.set(
            Ty::Str,
            Rvalue::Runtime {
                op: RtOp::DataDescribe,
                args: vec![d],
            },
        )
    }

    /// Unless `cond`, fails with `expected` and the document as found.
    fn doc_require(&mut self, cx: &mut Cx, dec: &Decoding, cond: Operand, expected: &str) -> R<()> {
        let (els, ()) = cx.nested(|cx| {
            let found = Self::describe_doc(cx, dec.d.clone());
            let expected = Operand::Str(expected.to_string());
            Self::doc_fail(cx, dec, dec.path.clone(), expected, found);
            Ok(())
        })?;
        cx.emit(Stmt::If {
            cond,
            then: Vec::new(),
            els,
        });
        Ok(())
    }

    /// In `decode_text`: an `Int`, `Float` or `Bool` written as a document's
    /// own scalar or as text (`to_int`, `to_float`, exactly `true`/`false`).
    fn text_scalar(
        &mut self,
        cx: &mut Cx,
        dec: &Decoding,
        def: &str,
        t: Ty,
        checked: &CheckedTy,
    ) -> R<Operand> {
        let at = dec.at;
        let shape = checked.to_string();
        let tag = cx.set(Ty::Int, Rvalue::Tag(dec.d.clone()));
        let is_text = self.int_eq(cx, tag, Operand::Int(D_TEXT as i128), at);
        let res = cx.local(t);
        let (then, ()) = cx.nested(|cx| {
            let s = Self::doc_payload(cx, dec, D_TEXT, Ty::Str);
            let v = if def == checked::BOOL {
                let site = self.site(at.module, at.span);
                let word = |cx: &mut Cx, w: &str| {
                    cx.set(
                        Ty::Bool,
                        Rvalue::Binary {
                            op: Op::Eq,
                            ty: Ty::Str,
                            lhs: s.clone(),
                            rhs: Operand::Str(w.to_string()),
                            site: site.clone(),
                        },
                    )
                };
                let yes = word(cx, "true");
                let ok = cx.local(Ty::Bool);
                cx.emit(Stmt::Set(ok, Rvalue::Use(yes.clone())));
                let (no_branch, ()) = cx.nested(|cx| {
                    let no = word(cx, "false");
                    cx.emit(Stmt::Set(ok, Rvalue::Use(no)));
                    Ok(())
                })?;
                cx.emit(Stmt::If {
                    cond: yes.clone(),
                    then: Vec::new(),
                    els: no_branch,
                });
                self.doc_require(cx, dec, Operand::Local(ok), &shape)?;
                yes
            } else {
                let parsed = CheckedTy::Named(
                    DefId(checked::RESULT.to_string()),
                    vec![
                        checked.clone(),
                        CheckedTy::Named(DefId(checked::STRING.to_string()), Vec::new()),
                    ],
                );
                let Ty::Obj(r) = self.ir_ty(at.module, at.span, &parsed)? else {
                    return Err(self.unsupported(at.module, at.span, "decoding text"));
                };
                let op = if def == checked::INT {
                    RtOp::StrToInt(r)
                } else {
                    RtOp::StrToFloat(r)
                };
                let result = cx.set(Ty::Obj(r), Rvalue::Runtime { op, args: vec![s] });
                let tag = cx.set(Ty::Int, Rvalue::Tag(result.clone()));
                let ok = self.int_eq(cx, tag, Operand::Int(0), at);
                self.doc_require(cx, dec, ok, &shape)?;
                cx.set(
                    t,
                    Rvalue::Field {
                        obj: result,
                        ty: r,
                        variant: 0,
                        index: 0,
                    },
                )
            };
            cx.emit(Stmt::Set(res, Rvalue::Use(v)));
            Ok(())
        })?;
        let strict = Decoding {
            text: false,
            ..dec.clone()
        };
        let (els, ()) = cx.nested(|cx| {
            let v = self.decode_body(cx, &strict, t, checked)?;
            cx.emit(Stmt::Set(res, Rvalue::Use(v)));
            Ok(())
        })?;
        cx.emit(Stmt::If {
            cond: is_text,
            then,
            els,
        });
        Ok(Operand::Local(res))
    }

    /// `null`, or (in `decode_text`) whether the document is empty text,
    /// which reads as `None`.
    fn empty_text(&mut self, cx: &mut Cx, dec: &Decoding, null: Operand) -> R<Operand> {
        let at = dec.at;
        let none = cx.local(Ty::Bool);
        cx.emit(Stmt::Set(none, Rvalue::Use(null.clone())));
        let (els, ()) = cx.nested(|cx| {
            let tag = cx.set(Ty::Int, Rvalue::Tag(dec.d.clone()));
            let is_text = self.int_eq(cx, tag, Operand::Int(D_TEXT as i128), at);
            let (then, ()) = cx.nested(|cx| {
                let s = Self::doc_payload(cx, dec, D_TEXT, Ty::Str);
                let site = self.site(at.module, at.span);
                let empty = cx.set(
                    Ty::Bool,
                    Rvalue::Binary {
                        op: Op::Eq,
                        ty: Ty::Str,
                        lhs: s,
                        rhs: Operand::Str(String::new()),
                        site,
                    },
                );
                cx.emit(Stmt::Set(none, Rvalue::Use(empty)));
                Ok(())
            })?;
            cx.emit(Stmt::If {
                cond: is_text,
                then,
                els: Vec::new(),
            });
            Ok(())
        })?;
        cx.emit(Stmt::If {
            cond: null,
            then: Vec::new(),
            els,
        });
        Ok(Operand::Local(none))
    }

    /// A value from text, which formats without its type write as text: the
    /// `Ok` of the std function `parser` (`Base64.decode` for `Bytes`,
    /// `Time.parse_rfc3339` for dates and times), as the interpreter does.
    fn parsed_by(
        &mut self,
        cx: &mut Cx,
        dec: &Decoding,
        parser: (&str, &str),
        text: Operand,
        t: Ty,
        expected: &str,
    ) -> R<Operand> {
        let at = dec.at;
        let owner = DefId(parser.0.to_string());
        let Some((method, body)) = self
            .find_method(&owner, parser.1)
            .and_then(|m| m.body.map(|b| (m, b)))
        else {
            return Err(self.unsupported(at.module, at.span, "decoding from text"));
        };
        let key = format!("{}#{}", owner.0, parser.1);
        let func = self.lower_fn(key, method.module, method.sig, body, None, Subst::new());
        if let Some(u) = self.failed.get(&func) {
            return Err(u.clone());
        }
        let Some(Ty::Obj(res)) = self.funcs[func].as_ref().map(|f| f.ret) else {
            return Err(self.unsupported(at.module, at.span, "decoding from text"));
        };
        let r = self.call_derived(cx, func, vec![text], Ty::Obj(res), at);
        let tag = cx.set(Ty::Int, Rvalue::Tag(r.clone()));
        let ok = self.int_eq(cx, tag, Operand::Int(0), at);
        self.doc_require(cx, dec, ok, expected)?;
        Ok(cx.set(
            t,
            Rvalue::Field {
                obj: r,
                ty: res,
                variant: 0,
                index: 0,
            },
        ))
    }

    fn doc_payload(cx: &mut Cx, dec: &Decoding, variant: usize, ty: Ty) -> Operand {
        cx.set(
            ty,
            Rvalue::Field {
                obj: dec.d.clone(),
                ty: dec.doc.data,
                variant,
                index: 0,
            },
        )
    }

    /// Decodes `x` into `checked` at `path`, returning its error at once.
    fn doc_try(
        &mut self,
        cx: &mut Cx,
        dec: &Decoding,
        t: Ty,
        checked: &CheckedTy,
        x: Operand,
        path: Operand,
    ) -> R<Operand> {
        // A scalar is decoded in place: a call returning a `Result` would
        // allocate one per field; a failure returns from this decoder alike.
        if let CheckedTy::Named(def, args) = checked
            && args.is_empty()
            && matches!(
                def.0.as_str(),
                checked::INT | checked::FLOAT | checked::BOOL | checked::STRING
            )
        {
            let inner = Decoding {
                d: x,
                path,
                ..dec.clone()
            };
            return self.decode_body(cx, &inner, t, checked);
        }
        let f = self.data_decoder(dec.at, t, checked, dec.text)?;
        let Ty::Obj(rt) = self.ir_ty(
            dec.at.module,
            dec.at.span,
            &CheckedTy::Named(
                DefId(checked::RESULT.to_string()),
                vec![
                    checked.clone(),
                    CheckedTy::Named(DefId(DATA_ERROR_DEF.to_string()), Vec::new()),
                ],
            ),
        )?
        else {
            return Err(self.unsupported(dec.at.module, dec.at.span, "decoding here"));
        };
        let r = self.call_derived(cx, f, vec![x, path], Ty::Obj(rt), dec.at);
        let tag = cx.set(Ty::Int, Rvalue::Tag(r.clone()));
        let failed = self.int_eq(cx, tag, Operand::Int(1), dec.at);
        let then = vec![Stmt::Set(
            cx.local(Ty::Obj(dec.doc.error)),
            Rvalue::Field {
                obj: r.clone(),
                ty: rt,
                variant: 1,
                index: 0,
            },
        )];
        let Stmt::Set(e, _) = then[0] else {
            unreachable!("a Set was just built")
        };
        let mut then = then;
        let back = cx.local(Ty::Obj(dec.res));
        then.push(Stmt::Set(
            back,
            Rvalue::New {
                ty: dec.res,
                variant: 1,
                fields: vec![Operand::Local(e)],
            },
        ));
        then.push(Stmt::Return(Operand::Local(back)));
        cx.emit(Stmt::If {
            cond: failed,
            then,
            els: Vec::new(),
        });
        Ok(cx.set(
            t,
            Rvalue::Field {
                obj: r,
                ty: rt,
                variant: 0,
                index: 0,
            },
        ))
    }

    fn decode_body(
        &mut self,
        cx: &mut Cx,
        dec: &Decoding,
        t: Ty,
        checked: &CheckedTy,
    ) -> R<Operand> {
        let at = dec.at;
        let shape = checked.to_string();
        let tag = cx.set(Ty::Int, Rvalue::Tag(dec.d.clone()));
        let is = |this: &mut Self, cx: &mut Cx, k: usize| {
            this.int_eq(cx, tag.clone(), Operand::Int(k as i128), at)
        };
        let CheckedTy::Named(def, args) = checked else {
            return Err(self.unsupported(at.module, at.span, "decoding into this type"));
        };
        let arg = |i: usize| args.get(i).cloned().unwrap_or(CheckedTy::Error);
        if dec.text
            && matches!(
                def.0.as_str(),
                checked::INT | checked::FLOAT | checked::BOOL
            )
        {
            return self.text_scalar(cx, dec, &def.0, t, checked);
        }
        let scalar = match def.0.as_str() {
            checked::INT => Some(D_INT),
            checked::BOOL => Some(D_BOOL),
            checked::STRING => Some(D_TEXT),
            _ => None,
        };
        if let Some(k) = scalar {
            let ok = is(self, cx, k);
            self.doc_require(cx, dec, ok, &shape)?;
            return Ok(Self::doc_payload(cx, dec, k, t));
        }
        match def.0.as_str() {
            BYTES | DATETIME_DEF => {
                let (own, parser, expected) = if def.0 == BYTES {
                    (
                        D_BYTES,
                        ("std.encoding::Base64", "decode"),
                        "Bytes as base64",
                    )
                } else {
                    (
                        D_TIME,
                        ("std.time::Time", "parse_rfc3339"),
                        "Time.DateTime as RFC 3339",
                    )
                };
                let res = cx.local(t);
                let bytes = is(self, cx, own);
                let (then, ()) = cx.nested(|cx| {
                    let b = Self::doc_payload(cx, dec, own, t);
                    cx.emit(Stmt::Set(res, Rvalue::Use(b)));
                    Ok(())
                })?;
                let (els, ()) = cx.nested(|cx| {
                    let text = is(self, cx, D_TEXT);
                    self.doc_require(cx, dec, text, &shape)?;
                    let s = Self::doc_payload(cx, dec, D_TEXT, Ty::Str);
                    let b = self.parsed_by(cx, dec, parser, s, t, expected)?;
                    cx.emit(Stmt::Set(res, Rvalue::Use(b)));
                    Ok(())
                })?;
                cx.emit(Stmt::If {
                    cond: bytes,
                    then,
                    els,
                });
                Ok(Operand::Local(res))
            }
            checked::FLOAT => {
                let res = cx.local(Ty::Float);
                let float = is(self, cx, D_FLOAT);
                let (els, ()) = cx.nested(|cx| {
                    let int = is(self, cx, D_INT);
                    self.doc_require(cx, dec, int, &shape)?;
                    let n = Self::doc_payload(cx, dec, D_INT, Ty::Int);
                    cx.emit(Stmt::Set(
                        res,
                        Rvalue::Runtime {
                            op: RtOp::IntToFloat,
                            args: vec![n],
                        },
                    ));
                    Ok(())
                })?;
                let (then, ()) = cx.nested(|cx| {
                    let x = Self::doc_payload(cx, dec, D_FLOAT, Ty::Float);
                    cx.emit(Stmt::Set(res, Rvalue::Use(x)));
                    Ok(())
                })?;
                cx.emit(Stmt::If {
                    cond: float,
                    then,
                    els,
                });
                Ok(Operand::Local(res))
            }
            checked::UNIT => {
                let null = is(self, cx, D_NULL);
                self.doc_require(cx, dec, null, &shape)?;
                Ok(Operand::Unit)
            }
            DATA_DEF => Ok(dec.d.clone()),
            checked::OPTION => {
                let Ty::Obj(o) = t else {
                    return Err(self.unsupported(at.module, at.span, "decoding into this type"));
                };
                let res = cx.local(t);
                let mut null = is(self, cx, D_NULL);
                if dec.text {
                    null = self.empty_text(cx, dec, null)?;
                }
                let (els, ()) = cx.nested(|cx| {
                    let pt = self.field_ty(o, 0, 0);
                    let x = self.doc_try(cx, dec, pt, &arg(0), dec.d.clone(), dec.path.clone())?;
                    cx.emit(Stmt::Set(
                        res,
                        Rvalue::New {
                            ty: o,
                            variant: 0,
                            fields: vec![x],
                        },
                    ));
                    Ok(())
                })?;
                let then = vec![Stmt::Set(
                    res,
                    Rvalue::New {
                        ty: o,
                        variant: 1,
                        fields: Vec::new(),
                    },
                )];
                cx.emit(Stmt::If {
                    cond: null,
                    then,
                    els,
                });
                Ok(Operand::Local(res))
            }
            checked::LIST | SET => {
                let ok = is(self, cx, D_LIST);
                self.doc_require(cx, dec, ok, &shape)?;
                let Ty::Obj(o) = t else {
                    return Err(self.unsupported(at.module, at.span, "decoding into this type"));
                };
                let item = match &self.types[o] {
                    ObjType::List { item } | ObjType::Set { item } => *item,
                    _ => Ty::Unit,
                };
                let lt = self.list_of(item);
                let items = Self::doc_payload(cx, dec, D_LIST, Ty::Obj(dec.doc.items));
                let out = cx.local(Ty::Obj(lt));
                cx.emit(Stmt::Set(
                    out,
                    Rvalue::Runtime {
                        op: RtOp::ListNew(lt),
                        args: Vec::new(),
                    },
                ));
                let i = cx.hold(Ty::Int, Operand::Int(0));
                let site = self.site(at.module, at.span);
                let ia = arg(0);
                self.each(cx, items, Ty::Obj(dec.doc.data), &site, |this, cx, x| {
                    let shown = this.display(cx, Operand::Local(i), Ty::Int);
                    let sub = this.concat(
                        cx,
                        vec![
                            dec.path.clone(),
                            Operand::Str("[".to_string()),
                            shown,
                            Operand::Str("]".to_string()),
                        ],
                        at,
                    );
                    let y = this.doc_try(cx, dec, item, &ia, x, sub)?;
                    Self::push_onto(cx, out, y);
                    let site = this.site(at.module, at.span);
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
                    Ok(())
                })?;
                if def.0 == SET {
                    return Ok(cx.set(
                        t,
                        Rvalue::Runtime {
                            op: RtOp::SetOf(o),
                            args: vec![Operand::Local(out)],
                        },
                    ));
                }
                Ok(Operand::Local(out))
            }
            MAP => self.decode_map(cx, dec, t, &arg(0), &arg(1), &shape),
            _ => self.decode_data(cx, dec, t, def, args, &shape, tag),
        }
    }

    fn decode_map(
        &mut self,
        cx: &mut Cx,
        dec: &Decoding,
        t: Ty,
        kc: &CheckedTy,
        vc: &CheckedTy,
        shape: &str,
    ) -> R<Operand> {
        let at = dec.at;
        let Ty::Obj(o) = t else {
            return Err(self.unsupported(at.module, at.span, "decoding into this type"));
        };
        let ObjType::Map { key, value } = self.types[o] else {
            return Err(self.unsupported(at.module, at.span, "decoding into this type"));
        };
        let tag = cx.set(Ty::Int, Rvalue::Tag(dec.d.clone()));
        let out = cx.local(t);
        cx.emit(Stmt::Set(
            out,
            Rvalue::Runtime {
                op: RtOp::MapNew(o),
                args: Vec::new(),
            },
        ));
        let site = self.site(at.module, at.span);
        if key == Ty::Str {
            let ok = self.int_eq(cx, tag, Operand::Int(D_TABLE as i128), at);
            self.doc_require(cx, dec, ok, shape)?;
            let entries = Self::doc_payload(cx, dec, D_TABLE, Ty::Obj(dec.doc.entries));
            self.each(cx, entries, Ty::Obj(dec.doc.entry), &site, |this, cx, e| {
                let field = |cx: &mut Cx, i: usize, ty: Ty| {
                    cx.set(
                        ty,
                        Rvalue::Field {
                            obj: e.clone(),
                            ty: dec.doc.entry,
                            variant: 0,
                            index: i,
                        },
                    )
                };
                let k = field(cx, 0, Ty::Str);
                let x = field(cx, 1, Ty::Obj(dec.doc.data));
                let sub = this.join_path(cx, dec.path.clone(), k.clone(), at)?;
                let y = this.doc_try(cx, dec, value, vc, x, sub)?;
                cx.emit(Stmt::Set(
                    out,
                    Rvalue::Runtime {
                        op: RtOp::MapInsert,
                        args: vec![Operand::Local(out), k, y],
                    },
                ));
                Ok(())
            })?;
            return Ok(Operand::Local(out));
        }
        let ok = self.int_eq(cx, tag, Operand::Int(D_LIST as i128), at);
        self.doc_require(cx, dec, ok, shape)?;
        let items = Self::doc_payload(cx, dec, D_LIST, Ty::Obj(dec.doc.items));
        let i = cx.hold(Ty::Int, Operand::Int(0));
        self.each(cx, items, Ty::Obj(dec.doc.data), &site, |this, cx, pair| {
            let shown = this.display(cx, Operand::Local(i), Ty::Int);
            let here = this.concat(
                cx,
                vec![
                    dec.path.clone(),
                    Operand::Str("[".to_string()),
                    shown,
                    Operand::Str("]".to_string()),
                ],
                at,
            );
            // A pair is a list of two documents.
            let ptag = cx.set(Ty::Int, Rvalue::Tag(pair.clone()));
            let listed = this.int_eq(cx, ptag, Operand::Int(D_LIST as i128), at);
            let parts = cx.local(Ty::Obj(dec.doc.items));
            let two = cx.hold(Ty::Bool, Operand::Bool(false));
            let (then, ()) = cx.nested(|cx| {
                cx.emit(Stmt::Set(
                    parts,
                    Rvalue::Field {
                        obj: pair.clone(),
                        ty: dec.doc.data,
                        variant: D_LIST,
                        index: 0,
                    },
                ));
                let n = cx.set(
                    Ty::Int,
                    Rvalue::Runtime {
                        op: RtOp::ListLen,
                        args: vec![Operand::Local(parts)],
                    },
                );
                let is_two = this.int_eq(cx, n, Operand::Int(2), at);
                cx.emit(Stmt::Set(two, Rvalue::Use(is_two)));
                Ok(())
            })?;
            cx.emit(Stmt::If {
                cond: listed,
                then,
                els: Vec::new(),
            });
            let (els, ()) = cx.nested(|cx| {
                let found = Self::describe_doc(cx, pair.clone());
                let expected = Operand::Str("a [key, value] pair".to_string());
                Self::doc_fail(cx, dec, here.clone(), expected, found);
                Ok(())
            })?;
            cx.emit(Stmt::If {
                cond: Operand::Local(two),
                then: Vec::new(),
                els,
            });
            let part = |cx: &mut Cx, i: i128| {
                cx.set(
                    Ty::Obj(dec.doc.data),
                    Rvalue::Runtime {
                        op: RtOp::ListAt,
                        args: vec![Operand::Local(parts), Operand::Int(i)],
                    },
                )
            };
            let (kx, vx) = (part(cx, 0), part(cx, 1));
            let kp = this.concat(cx, vec![here.clone(), Operand::Str("[0]".to_string())], at);
            let k = this.doc_try(cx, dec, key, kc, kx, kp)?;
            let vp = this.concat(cx, vec![here, Operand::Str("[1]".to_string())], at);
            let v = this.doc_try(cx, dec, value, vc, vx, vp)?;
            cx.emit(Stmt::Set(
                out,
                Rvalue::Runtime {
                    op: RtOp::MapInsert,
                    args: vec![Operand::Local(out), k, v],
                },
            ));
            let site = this.site(at.module, at.span);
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
            Ok(())
        })?;
        Ok(Operand::Local(out))
    }

    /// A record or enum from its document: a table of fields for a record;
    /// text for a unit variant; a one-entry table naming any other variant.
    #[allow(clippy::too_many_arguments)]
    fn decode_data(
        &mut self,
        cx: &mut Cx,
        dec: &Decoding,
        t: Ty,
        def: &DefId,
        args: &[CheckedTy],
        shape: &str,
        tag: Operand,
    ) -> R<Operand> {
        let at = dec.at;
        let Ty::Obj(o) = t else {
            return Err(self.unsupported(at.module, at.span, "decoding into this type"));
        };
        let map = self.env.subst_for(def, args);
        match self.env.items.get(def) {
            Some(Item::Record { module, decl }) => {
                let (module, decl) = (*module, *decl);
                let ok = self.int_eq(cx, tag, Operand::Int(D_TABLE as i128), at);
                self.doc_require(cx, dec, ok, shape)?;
                let entries = Self::doc_payload(cx, dec, D_TABLE, Ty::Obj(dec.doc.entries));
                let v = self.record_from_entries(
                    cx,
                    dec,
                    o,
                    0,
                    module,
                    &decl.fields,
                    &map,
                    entries,
                    dec.path.clone(),
                )?;
                self.doc_invariants(cx, dec, module, &decl.invariants, v.clone(), t, def)?;
                Ok(v)
            }
            Some(Item::Enum { module, decl }) => {
                let (module, decl) = (*module, *decl);
                let res = cx.local(t);
                let done = cx.hold(Ty::Bool, Operand::Bool(false));
                // Unit variants come as text.
                let text = self.int_eq(cx, tag.clone(), Operand::Int(D_TEXT as i128), at);
                let (then, ()) = cx.nested(|cx| {
                    let s = Self::doc_payload(cx, dec, D_TEXT, Ty::Str);
                    for (vi, v) in decl.variants.iter().enumerate() {
                        if !matches!(v.payload, VariantPayload::Unit) {
                            continue;
                        }
                        let site = self.site(at.module, at.span);
                        let same = cx.set(
                            Ty::Bool,
                            Rvalue::Binary {
                                op: Op::Eq,
                                ty: Ty::Str,
                                lhs: s.clone(),
                                rhs: Operand::Str(v.name.name.clone()),
                                site,
                            },
                        );
                        cx.emit(Stmt::If {
                            cond: same,
                            then: vec![
                                Stmt::Set(
                                    res,
                                    Rvalue::New {
                                        ty: o,
                                        variant: vi,
                                        fields: Vec::new(),
                                    },
                                ),
                                Stmt::Set(done, Rvalue::Use(Operand::Bool(true))),
                            ],
                            els: Vec::new(),
                        });
                    }
                    Ok(())
                })?;
                cx.emit(Stmt::If {
                    cond: text,
                    then,
                    els: Vec::new(),
                });
                // Other variants come as a table of one entry.
                let table = self.int_eq(cx, tag, Operand::Int(D_TABLE as i128), at);
                let (then, ()) = cx.nested(|cx| {
                    let entries = Self::doc_payload(cx, dec, D_TABLE, Ty::Obj(dec.doc.entries));
                    let n = cx.set(
                        Ty::Int,
                        Rvalue::Runtime {
                            op: RtOp::ListLen,
                            args: vec![entries.clone()],
                        },
                    );
                    let one = self.int_eq(cx, n, Operand::Int(1), at);
                    let (inner, ()) = cx.nested(|cx| {
                        let e = cx.set(
                            Ty::Obj(dec.doc.entry),
                            Rvalue::Runtime {
                                op: RtOp::ListAt,
                                args: vec![entries, Operand::Int(0)],
                            },
                        );
                        let field = |cx: &mut Cx, i: usize, ty: Ty| {
                            cx.set(
                                ty,
                                Rvalue::Field {
                                    obj: e.clone(),
                                    ty: dec.doc.entry,
                                    variant: 0,
                                    index: i,
                                },
                            )
                        };
                        let k = field(cx, 0, Ty::Str);
                        let x = field(cx, 1, Ty::Obj(dec.doc.data));
                        for (vi, v) in decl.variants.iter().enumerate() {
                            if matches!(v.payload, VariantPayload::Unit) {
                                continue;
                            }
                            let site = self.site(at.module, at.span);
                            let same = cx.set(
                                Ty::Bool,
                                Rvalue::Binary {
                                    op: Op::Eq,
                                    ty: Ty::Str,
                                    lhs: k.clone(),
                                    rhs: Operand::Str(v.name.name.clone()),
                                    site,
                                },
                            );
                            let (then, ()) = cx.nested(|cx| {
                                let name = Operand::Str(v.name.name.clone());
                                let here = self.join_path(cx, dec.path.clone(), name, at)?;
                                let value = match &v.payload {
                                    VariantPayload::Positional(pt) => {
                                        let pc = self.env.lower(module, pt).subst(&map);
                                        let pty = self.field_ty(o, vi, 0);
                                        let y = self.doc_try(cx, dec, pty, &pc, x.clone(), here)?;
                                        cx.set(
                                            t,
                                            Rvalue::New {
                                                ty: o,
                                                variant: vi,
                                                fields: vec![y],
                                            },
                                        )
                                    }
                                    VariantPayload::Fields(fs) => {
                                        let inner = Decoding {
                                            d: x.clone(),
                                            path: here.clone(),
                                            ..dec.clone()
                                        };
                                        let xtag = cx.set(Ty::Int, Rvalue::Tag(x.clone()));
                                        let is_table = self.int_eq(
                                            cx,
                                            xtag,
                                            Operand::Int(D_TABLE as i128),
                                            at,
                                        );
                                        self.doc_require(cx, &inner, is_table, "an object")?;
                                        let fe = Self::doc_payload(
                                            cx,
                                            &inner,
                                            D_TABLE,
                                            Ty::Obj(dec.doc.entries),
                                        );
                                        self.record_from_entries(
                                            cx, dec, o, vi, module, fs, &map, fe, here,
                                        )?
                                    }
                                    VariantPayload::Unit => Operand::Unit,
                                };
                                cx.emit(Stmt::Set(res, Rvalue::Use(value)));
                                cx.emit(Stmt::Set(done, Rvalue::Use(Operand::Bool(true))));
                                Ok(())
                            })?;
                            cx.emit(Stmt::If {
                                cond: same,
                                then,
                                els: Vec::new(),
                            });
                        }
                        Ok(())
                    })?;
                    cx.emit(Stmt::If {
                        cond: one,
                        then: inner,
                        els: Vec::new(),
                    });
                    Ok(())
                })?;
                cx.emit(Stmt::If {
                    cond: table,
                    then,
                    els: Vec::new(),
                });
                self.doc_require(cx, dec, Operand::Local(done), shape)?;
                Ok(Operand::Local(res))
            }
            _ => Err(self.unsupported(at.module, at.span, "decoding into this type")),
        }
    }

    /// A record (or a variant with fields) from table entries: each field by
    /// its document name, then the field refinements, as `writ test` decodes.
    #[allow(clippy::too_many_arguments)]
    fn record_from_entries(
        &mut self,
        cx: &mut Cx,
        dec: &Decoding,
        o: usize,
        variant: usize,
        module: usize,
        fields: &'a [FieldDecl],
        map: &Subst,
        entries: Operand,
        path: Operand,
    ) -> R<Operand> {
        let at = dec.at;
        let site = self.site(at.module, at.span);
        let mut values = Vec::new();
        let mut paths = Vec::new();
        let in_order = self.entries_in_order(cx, dec, module, fields, entries.clone(), &site);
        for (i, f) in fields.iter().enumerate() {
            let key = crate::interp::document_name(f);
            let fc = self.env.lower(module, &f.ty).subst(map);
            let ft = self.field_ty(o, variant, i);
            let here = self.join_path(cx, path.clone(), Operand::Str(key.clone()), at)?;
            let found = cx.local(Ty::Obj(dec.doc.data));
            let has = cx.hold(Ty::Bool, Operand::Bool(false));
            // When the keys are the fields in order, field i is entry i: no search.
            let (direct, ()) = cx.nested(|cx| {
                let e = cx.set(
                    Ty::Obj(dec.doc.entry),
                    Rvalue::Runtime {
                        op: RtOp::ListAt,
                        args: vec![entries.clone(), Operand::Int(i as i128)],
                    },
                );
                cx.emit(Stmt::Set(
                    found,
                    Rvalue::Field {
                        obj: e,
                        ty: dec.doc.entry,
                        variant: 0,
                        index: 1,
                    },
                ));
                cx.emit(Stmt::Set(has, Rvalue::Use(Operand::Bool(true))));
                Ok(())
            })?;
            let (search, ()) = cx.nested(|cx| {
                self.each(
                    cx,
                    entries.clone(),
                    Ty::Obj(dec.doc.entry),
                    &site,
                    |this, cx, e| {
                        let k = cx.set(
                            Ty::Str,
                            Rvalue::Field {
                                obj: e.clone(),
                                ty: dec.doc.entry,
                                variant: 0,
                                index: 0,
                            },
                        );
                        let site = this.site(at.module, at.span);
                        let same = cx.set(
                            Ty::Bool,
                            Rvalue::Binary {
                                op: Op::Eq,
                                ty: Ty::Str,
                                lhs: k,
                                rhs: Operand::Str(key.clone()),
                                site,
                            },
                        );
                        let first = cx.set(Ty::Bool, Rvalue::Not(Operand::Local(has)));
                        let both = this.both(cx, same, first);
                        cx.emit(Stmt::If {
                            cond: both,
                            then: vec![
                                Stmt::Set(
                                    found,
                                    Rvalue::Field {
                                        obj: e,
                                        ty: dec.doc.entry,
                                        variant: 0,
                                        index: 1,
                                    },
                                ),
                                Stmt::Set(has, Rvalue::Use(Operand::Bool(true))),
                            ],
                            els: Vec::new(),
                        });
                        Ok(())
                    },
                )
            })?;
            cx.emit(Stmt::If {
                cond: Operand::Local(in_order),
                then: direct,
                els: search,
            });
            let value = cx.local(ft);
            let (then, ()) = cx.nested(|cx| {
                let y = self.doc_try(cx, dec, ft, &fc, Operand::Local(found), here.clone())?;
                cx.emit(Stmt::Set(value, Rvalue::Use(y)));
                Ok(())
            })?;
            let (els, ()) = cx.nested(|cx| {
                if fc.is(checked::OPTION) {
                    let Ty::Obj(opt) = ft else {
                        return Ok(());
                    };
                    cx.emit(Stmt::Set(
                        value,
                        Rvalue::New {
                            ty: opt,
                            variant: 1,
                            fields: Vec::new(),
                        },
                    ));
                } else {
                    let expected = Operand::Str(self.src(module, f.ty.span).to_string());
                    let nothing = Operand::Str("nothing".to_string());
                    Self::doc_fail(cx, dec, here.clone(), expected, nothing);
                }
                Ok(())
            })?;
            cx.emit(Stmt::If {
                cond: Operand::Local(has),
                then,
                els,
            });
            values.push(Operand::Local(value));
            paths.push(here);
        }
        let v = cx.set(
            Ty::Obj(o),
            Rvalue::New {
                ty: o,
                variant,
                fields: values.clone(),
            },
        );
        // Field refinements: each failure the checks would report becomes
        // this field's `Data.Error`.
        for (i, f) in fields.iter().enumerate() {
            if !self.deep_refined(module, &f.ty) {
                continue;
            }
            let ft = self.field_ty(o, variant, i);
            let (stmts, ()) = cx
                .nested(|cx| self.refinement(cx, module, &f.ty, values[i].clone(), ft, "", None))?;
            let (with, ()) = cx.nested(|cx| {
                let found = self.display(cx, values[i].clone(), ft);
                let expected = Operand::Str(self.src(module, f.ty.span).to_string());
                Self::doc_fail(cx, dec, paths[i].clone(), expected, found);
                Ok(())
            })?;
            for s in rewrite_fails(stmts, &with) {
                cx.emit(s);
            }
        }
        Ok(v)
    }

    /// Whether a table's first entries are the record's fields, in order: the
    /// common case (SQL rows, documents written by Writ), checked once per table.
    fn entries_in_order(
        &mut self,
        cx: &mut Cx,
        dec: &Decoding,
        _module: usize,
        fields: &'a [FieldDecl],
        entries: Operand,
        site: &Site,
    ) -> Local {
        let n = cx.set(
            Ty::Int,
            Rvalue::Runtime {
                op: RtOp::ListLen,
                args: vec![entries.clone()],
            },
        );
        let enough = cx.set(
            Ty::Bool,
            Rvalue::Binary {
                op: Op::Ge,
                ty: Ty::Int,
                lhs: n,
                rhs: Operand::Int(fields.len() as i128),
                site: site.clone(),
            },
        );
        let ok = cx.hold(Ty::Bool, enough);
        for (i, f) in fields.iter().enumerate() {
            let key = crate::interp::document_name(f);
            let (then, ()) = cx
                .nested(|cx| {
                    let e = cx.set(
                        Ty::Obj(dec.doc.entry),
                        Rvalue::Runtime {
                            op: RtOp::ListAt,
                            args: vec![entries.clone(), Operand::Int(i as i128)],
                        },
                    );
                    let k = cx.set(
                        Ty::Str,
                        Rvalue::Field {
                            obj: e,
                            ty: dec.doc.entry,
                            variant: 0,
                            index: 0,
                        },
                    );
                    let same = cx.set(
                        Ty::Bool,
                        Rvalue::Binary {
                            op: Op::Eq,
                            ty: Ty::Str,
                            lhs: k,
                            rhs: Operand::Str(key),
                            site: site.clone(),
                        },
                    );
                    cx.emit(Stmt::Set(ok, Rvalue::Use(same)));
                    Ok(())
                })
                .unwrap_or_default();
            cx.emit(Stmt::If {
                cond: Operand::Local(ok),
                then,
                els: Vec::new(),
            });
        }
        ok
    }

    /// A decoded record's invariants: a failure becomes a `Data.Error` at the record.
    #[allow(clippy::too_many_arguments)]
    fn doc_invariants(
        &mut self,
        cx: &mut Cx,
        dec: &Decoding,
        module: usize,
        invariants: &'a [Expr],
        v: Operand,
        t: Ty,
        _def: &DefId,
    ) -> R<()> {
        for inv in invariants {
            let saved_module = std::mem::replace(&mut cx.module, module);
            let saved_self = cx.self_value.replace(v.clone());
            let subst = match t {
                Ty::Obj(o) => self.data_substs.get(&o).cloned().unwrap_or_default(),
                _ => Subst::new(),
            };
            let saved_subst = std::mem::replace(&mut cx.subst, subst);
            let ok = self.expr(cx, inv);
            cx.module = saved_module;
            cx.self_value = saved_self;
            cx.subst = saved_subst;
            let ok = ok?;
            let (els, ()) = cx.nested(|cx| {
                let found = self.display(cx, v.clone(), t);
                let expected = Operand::Str(format!("invariant `{}`", self.src(module, inv.span)));
                Self::doc_fail(cx, dec, dec.path.clone(), expected, found);
                Ok(())
            })?;
            cx.emit(Stmt::If {
                cond: ok,
                then: Vec::new(),
                els,
            });
        }
        Ok(())
    }
}

/// Moves the failures of `stmts` reported at `from` to the call that
/// applies the function (`Site::applied`).
fn retarget(stmts: &mut [Stmt], from: &Site) {
    for s in stmts {
        match s {
            Stmt::Fail { site, .. } if site == from => *site = Site::applied(),
            Stmt::If { then, els, .. } => {
                retarget(then, from);
                retarget(els, from);
            }
            Stmt::Loop { body, step } => {
                retarget(body, from);
                retarget(step, from);
            }
            _ => {}
        }
    }
}

/// The libm function behind a `Float` method.
fn float_math(name: &str) -> Option<&'static str> {
    Some(match name {
        "sqrt" => "sqrt",
        "exp" => "exp",
        "ln" => "log",
        "log10" => "log10",
        "sin" => "sin",
        "cos" => "cos",
        "tan" => "tan",
        "asin" => "asin",
        "acos" => "acos",
        "atan" => "atan",
        "atan2" => "atan2",
        "pow" => "pow",
        "floor" => "floor",
        "ceil" => "ceil",
        "round" => "round",
        _ => return None,
    })
}

/// The runtime function of a native `String` method, and whether it builds a list.
fn text_native(method: &str) -> Option<(&'static str, bool)> {
    Some(match method {
        "position" => ("writ_str_position", false),
        "starts_with" => ("writ_str_starts_with", false),
        "ends_with" => ("writ_str_ends_with", false),
        "slice" => ("writ_str_slice", false),
        "split" => ("writ_str_split", true),
        "lines" => ("writ_str_lines", true),
        "trim" => ("writ_str_trim", false),
        "trim_start" => ("writ_str_trim_start", false),
        "trim_end" => ("writ_str_trim_end", false),
        "replace" => ("writ_str_replace", false),
        "to_upper" => ("writ_str_to_upper", false),
        "to_lower" => ("writ_str_to_lower", false),
        "eq_ignore_case" => ("writ_str_eq_ignore_case", false),
        _ => return None,
    })
}
