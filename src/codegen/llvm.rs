//! LLVM backend (`--compiler llvm`): Writ IR to LLVM IR text, which clang
//! optimises and compiles to an object file. No LLVM library is linked into
//! `writ`; the system's clang does the work (D130).
//!
//! It mirrors the Cranelift backend (`clif.rs`): the same object layout, the
//! same runtime calls and the same reference counting, so programs behave
//! alike under both. Locals live in stack slots, which LLVM's `mem2reg`
//! turns into registers. `Bool` and `Unit` are `i1`, heap values `ptr`.

use super::clif::{
    DescParts, RUNTIME_FUNCS, desc_parts, fs_table_descs, kind_in, listen_types, net_table_descs,
    nullable, small, sql_row_descs, sql_types, symbol,
};
use super::ir::{
    Func, MAX_DEPTH, ObjType, Op, Operand, Part, Program, RtOp, Rvalue, Site, Stmt, Ty,
    add_releases, movable, unread,
};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::process::Command;

/// Bytes before an object's first slot: the count and the descriptor.
const HEADER: i64 = 16;

/// The LLVM types values take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum T {
    Word,
    Float,
    Flag,
    Ptr,
}

impl T {
    fn name(self) -> &'static str {
        match self {
            T::Word => "i64",
            T::Float => "double",
            T::Flag => "i1",
            T::Ptr => "ptr",
        }
    }

    fn zero(self) -> &'static str {
        match self {
            T::Word => "0",
            T::Float => "0.0",
            T::Flag => "false",
            T::Ptr => "null",
        }
    }

    /// The type of a runtime parameter or result letter (`RUNTIME_FUNCS`).
    fn of_kind(k: char) -> T {
        match k {
            'f' => T::Float,
            'p' => T::Ptr,
            _ => T::Word,
        }
    }
}

fn lty(t: Ty) -> T {
    match t {
        Ty::Int => T::Word,
        Ty::Float => T::Float,
        Ty::Bool | Ty::Unit => T::Flag,
        Ty::Str | Ty::Obj(_) => T::Ptr,
    }
}

/// A value: an SSA name or a constant, with its type.
#[derive(Clone, Debug)]
struct V {
    t: T,
    s: String,
}

impl V {
    fn new(t: T, s: impl Into<String>) -> V {
        V { t, s: s.into() }
    }

    fn word(n: i64) -> V {
        V::new(T::Word, n.to_string())
    }

    fn typed(&self) -> String {
        format!("{} {}", self.t.name(), self.s)
    }
}

/// Compiles `program` for the host machine with clang (`$CLANG`, or `clang`).
pub fn object(program: &Program) -> Result<Vec<u8>, String> {
    let text = ir_text(program)?;
    // For debugging the backend: keep a copy of the IR clang compiles.
    if let Some(keep) = std::env::var_os("WRIT_LLVM_IR") {
        let _ = std::fs::write(keep, &text);
    }
    let scratch =
        super::Scratch::new().map_err(|e| format!("cannot create a build directory: {e}"))?;
    let (ll, obj) = (scratch.0.join("program.ll"), scratch.0.join("program.o"));
    std::fs::write(&ll, text).map_err(|e| format!("cannot write {}: {e}", ll.display()))?;
    let clang = std::env::var("CLANG").unwrap_or_else(|_| "clang".to_string());
    let output = Command::new(&clang)
        .args(["-O2", "-c", "-Wno-override-module"])
        .arg(&ll)
        .arg("-o")
        .arg(&obj)
        .output()
        .map_err(|e| format!("the LLVM backend needs clang, and `{clang}` did not run: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "clang rejected the generated LLVM IR:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    std::fs::read(&obj).map_err(|e| format!("cannot read {}: {e}", obj.display()))
}

/// The program as an LLVM module, in text form.
pub fn ir_text(program: &Program) -> Result<String, String> {
    let mut m = Module {
        program,
        data: String::new(),
        bytes: HashMap::new(),
        strings: HashMap::new(),
        descs: HashMap::new(),
        units: HashMap::new(),
        bigs: HashMap::new(),
        tables: HashMap::new(),
        runtime: RUNTIME_FUNCS
            .iter()
            .map(|(n, p, r)| (*n, (*p, *r)))
            .collect(),
    };
    let mut funcs = String::new();
    for (i, f) in program.funcs.iter().enumerate() {
        funcs.push_str(&m.function(i, f)?);
    }
    funcs.push_str(&m.entry(&program.entries));
    let mut out = String::from(
        "@writ_depth = external global i64\n\
         @writ_string_desc = external global i8\n\
         @writ_big_desc = external global i8\n\n",
    );
    for (name, params, results) in RUNTIME_FUNCS {
        let params: Vec<&str> = params.iter().map(|k| T::of_kind(*k).name()).collect();
        let ret = results.first().map_or("void", |k| T::of_kind(*k).name());
        let _ = writeln!(out, "declare {ret} @{name}({})", params.join(", "));
    }
    for op in ["sadd", "ssub", "smul"] {
        let _ = writeln!(
            out,
            "declare {{ i64, i1 }} @llvm.{op}.with.overflow.i64(i64, i64)"
        );
    }
    out.push('\n');
    out.push_str(&m.data);
    out.push('\n');
    out.push_str(&funcs);
    // Branch weights for slow paths: big integers and overflow are rare.
    out.push_str("\n!0 = !{!\"branch_weights\", i32 1, i32 2000}\n");
    Ok(out)
}

/// The module being built: static data so far, by content.
struct Module<'p> {
    program: &'p Program,
    data: String,
    bytes: HashMap<Vec<u8>, String>,
    strings: HashMap<String, String>,
    descs: HashMap<(usize, usize), String>,
    units: HashMap<(usize, usize), String>,
    bigs: HashMap<i128, String>,
    /// `Fs` (false) and `Net` (true) descriptor tables, by result type.
    tables: HashMap<(bool, usize), String>,
    runtime: HashMap<&'static str, (&'static [char], &'static [char])>,
}

/// An LLVM string constant of `b`.
fn cstr(b: &[u8]) -> String {
    let mut s = String::from("c\"");
    for &c in b {
        if c.is_ascii_graphic() && c != b'"' && c != b'\\' || c == b' ' {
            s.push(c as char);
        } else {
            let _ = write!(s, "\\{c:02X}");
        }
    }
    s.push('"');
    s
}

fn func_name(i: usize, f: &Func) -> String {
    format!("@writ_{i}_{}", symbol(&f.name))
}

/// The return type: the result, then the final values of `var` parameters.
fn ret_ty(f: &Func) -> String {
    if f.outs.is_empty() {
        return lty(f.ret).name().to_string();
    }
    let mut all = vec![lty(f.ret).name()];
    all.extend(f.outs.iter().map(|o| lty(f.locals[*o]).name()));
    format!("{{ {} }}", all.join(", "))
}

impl Module<'_> {
    /// Raw bytes, NUL-terminated, for messages and names.
    fn bytes(&mut self, b: &[u8]) -> String {
        if let Some(n) = self.bytes.get(b) {
            return n.clone();
        }
        let name = format!("@writ_bytes_{}", self.bytes.len());
        let mut c = b.to_vec();
        c.push(0);
        let _ = writeln!(
            self.data,
            "{name} = private constant [{} x i8] {}, align 1",
            c.len(),
            cstr(&c)
        );
        self.bytes.insert(b.to_vec(), name.clone());
        name
    }

    /// A static string object for a literal.
    fn string(&mut self, s: &str) -> String {
        if let Some(n) = self.strings.get(s) {
            return n.clone();
        }
        let name = format!("@writ_string_{}", self.strings.len());
        let (ty, init) = if s.is_empty() {
            ("[0 x i8]".to_string(), "zeroinitializer".to_string())
        } else {
            (format!("[{} x i8]", s.len()), cstr(s.as_bytes()))
        };
        let _ = writeln!(
            self.data,
            "{name} = private global {{ i64, ptr, i64, {ty} }} {{ i64 -1, ptr @writ_string_desc, i64 {}, {ty} {init} }}, align 8",
            s.len()
        );
        self.strings.insert(s.to_string(), name.clone());
        name
    }

    /// A static big integer object for a literal beyond a word.
    fn big(&mut self, n: i128) -> String {
        if let Some(name) = self.bigs.get(&n) {
            return name.clone();
        }
        let name = format!("@writ_big_{}", self.bigs.len());
        let mut mag = n.unsigned_abs();
        let mut limbs = Vec::new();
        while mag > 0 {
            limbs.push(format!("i32 {}", mag as u32));
            mag >>= 32;
        }
        let count = limbs.len() as i64;
        let _ = writeln!(
            self.data,
            "{name} = private global {{ i64, ptr, i64, [{count} x i32] }} {{ i64 -1, ptr @writ_big_desc, i64 {}, [{count} x i32] [{}] }}, align 8",
            if n < 0 { -count } else { count },
            limbs.join(", ")
        );
        self.bigs.insert(n, name.clone());
        name
    }

    /// The descriptor of `ty`'s variant `variant`.
    fn desc(&mut self, ty: usize, variant: usize) -> String {
        if let Some(n) = self.descs.get(&(ty, variant)) {
            return n.clone();
        }
        let DescParts {
            kind,
            name,
            kinds,
            names,
            positional,
            nfields,
        } = desc_parts(&self.program.types, ty, variant);
        let (name_id, kinds_id, names_id) = (
            self.bytes(name.as_bytes()),
            self.bytes(&kinds),
            self.bytes(&names),
        );
        let global = format!("@writ_desc_{ty}_{variant}");
        let _ = writeln!(
            self.data,
            "{global} = private constant {{ i64, i64, ptr, i64, i64, ptr, ptr, i64, i64 }} {{ i64 {kind}, i64 {variant}, ptr {name_id}, i64 {}, i64 {nfields}, ptr {kinds_id}, ptr {names_id}, i64 {}, i64 {ty} }}, align 8",
            name.len(),
            i64::from(positional)
        );
        self.descs.insert((ty, variant), global.clone());
        global
    }

    /// The static object of a variant without fields.
    fn unit(&mut self, ty: usize, variant: usize) -> String {
        if let Some(n) = self.units.get(&(ty, variant)) {
            return n.clone();
        }
        let desc = self.desc(ty, variant);
        let name = format!("@writ_unit_{ty}_{variant}");
        let _ = writeln!(
            self.data,
            "{name} = private global {{ i64, ptr }} {{ i64 -1, ptr {desc} }}, align 8"
        );
        self.units.insert((ty, variant), name.clone());
        name
    }

    /// The runtime's `fs_types` (`net` false) or `net_types` for `res`.
    fn table(&mut self, net: bool, res: usize) -> Result<String, String> {
        if let Some(n) = self.tables.get(&(net, res)) {
            return Ok(n.clone());
        }
        let types = &self.program.types;
        let descs = if net {
            net_table_descs(types, res)?
        } else {
            fs_table_descs(types, res)?
        };
        let slots: Vec<String> = descs
            .into_iter()
            .map(|d| match d {
                Some((t, v)) => format!("ptr {}", self.desc(t, v)),
                None => "ptr null".to_string(),
            })
            .collect();
        let name = format!("@writ_{}_types_{res}", if net { "net" } else { "fs" });
        let _ = writeln!(
            self.data,
            "{name} = private constant [{} x ptr] [{}], align 8",
            slots.len(),
            slots.join(", ")
        );
        self.tables.insert((net, res), name.clone());
        Ok(name)
    }

    fn function(&mut self, index: usize, f: &Func) -> Result<String, String> {
        let mut released = f.clone();
        add_releases(&mut released);
        let f = &released;
        let mut head = String::new();
        for (l, t) in f.locals.iter().enumerate() {
            let t = lty(*t);
            let _ = writeln!(head, "  %l{l} = alloca {}, align 8", t.name());
            match f.params.iter().position(|p| *p == l) {
                Some(i) => {
                    let _ = writeln!(head, "  store {} %p{i}, ptr %l{l}", t.name());
                }
                None => {
                    let _ = writeln!(head, "  store {} {}, ptr %l{l}", t.name(), t.zero());
                }
            }
        }
        let mut g = Gen {
            m: self,
            out: String::new(),
            temps: 0,
            blocks: 0,
            tys: f.locals.clone(),
            loops: Vec::new(),
            result: f.result,
            movable: movable(f),
            unread: unread(f),
        };
        g.stmts(&f.body)?;
        g.br("epilogue");
        g.start("epilogue");
        g.stmts(&f.post)?;
        for (l, t) in f.locals.iter().enumerate() {
            if l != f.result && !f.outs.contains(&l) {
                let v = g.load(l);
                g.release(v, *t)?;
            }
        }
        let result = g.load(f.result);
        if f.outs.is_empty() {
            g.ins(&format!("ret {}", result.typed()));
        } else {
            let ty = ret_ty(f);
            let mut acc = "undef".to_string();
            let values = std::iter::once(result).chain(f.outs.iter().map(|o| g.load(*o)));
            for (i, v) in values.collect::<Vec<_>>().into_iter().enumerate() {
                let next = g.tmp();
                g.ins(&format!(
                    "{next} = insertvalue {ty} {acc}, {}, {i}",
                    v.typed()
                ));
                acc = next;
            }
            g.ins(&format!("ret {ty} {acc}"));
        }
        let body = g.out;
        let params: Vec<String> = f
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| format!("{} %p{i}", lty(f.locals[*p]).name()))
            .collect();
        Ok(format!(
            "define internal {} {}({}) {{\nentry:\n{head}{body}}}\n\n",
            ret_ty(f),
            func_name(index, f),
            params.join(", ")
        ))
    }

    /// `writ_entry(n)` runs entry point n.
    fn entry(&self, entries: &[usize]) -> String {
        let mut out = String::from(
            "define void @writ_entry(i64 %n) {\nentry:\n  switch i64 %n, label %done [",
        );
        for k in 0..entries.len() {
            let _ = write!(out, " i64 {k}, label %e{k}");
        }
        out.push_str(" ]\n");
        for (k, f) in entries.iter().enumerate() {
            let func = &self.program.funcs[*f];
            let _ = writeln!(
                out,
                "e{k}:\n  call {} {}()\n  br label %done",
                ret_ty(func),
                func_name(*f, func)
            );
        }
        out.push_str("done:\n  ret void\n}\n");
        out
    }
}

/// The state of one function being generated.
struct Gen<'a, 'p> {
    m: &'a mut Module<'p>,
    out: String,
    temps: usize,
    blocks: usize,
    tys: Vec<Ty>,
    /// (continue target, break target) of each enclosing loop.
    loops: Vec<(String, String)>,
    result: usize,
    movable: Vec<bool>,
    unread: Vec<bool>,
}

/// An `Int` word, and its value when it is a constant small enough for one.
type IntArg = (V, Option<i128>);

impl Gen<'_, '_> {
    fn tmp(&mut self) -> String {
        self.temps += 1;
        format!("%t{}", self.temps)
    }

    fn block(&mut self) -> String {
        self.blocks += 1;
        format!("b{}", self.blocks)
    }

    fn ins(&mut self, s: &str) {
        self.out.push_str("  ");
        self.out.push_str(s);
        self.out.push('\n');
    }

    /// Emits `rhs` into a new SSA value of type `t`.
    fn val(&mut self, t: T, rhs: &str) -> V {
        let n = self.tmp();
        self.ins(&format!("{n} = {rhs}"));
        V::new(t, n)
    }

    fn start(&mut self, b: &str) {
        let _ = writeln!(self.out, "{b}:");
    }

    fn br(&mut self, b: &str) {
        self.ins(&format!("br label %{b}"));
    }

    fn cond_br(&mut self, c: &V, then: &str, els: &str) {
        self.ins(&format!("br i1 {}, label %{then}, label %{els}", c.s));
    }

    /// After a jump: later code is unreachable but still needs a block.
    fn dead(&mut self) {
        let b = self.block();
        self.start(&b);
    }

    fn load(&mut self, l: usize) -> V {
        let t = lty(self.tys[l]);
        self.val(t, &format!("load {}, ptr %l{l}", t.name()))
    }

    fn store(&mut self, l: usize, v: V) {
        let v = self.coerce(v, lty(self.tys[l]));
        self.ins(&format!("store {}, ptr %l{l}", v.typed()));
    }

    fn clear(&mut self, l: usize) {
        let t = lty(self.tys[l]);
        self.store(l, V::new(t, t.zero()));
    }

    /// `v` as a value of type `to`: slots are words, so values move between
    /// types when they are stored in or loaded from objects.
    fn coerce(&mut self, v: V, to: T) -> V {
        let op = match (v.t, to) {
            (a, b) if a == b => return v,
            (T::Ptr, T::Word) => "ptrtoint",
            (T::Word, T::Ptr) => "inttoptr",
            (T::Flag, T::Word) => "zext",
            (T::Word, T::Flag) => "trunc",
            (T::Float, T::Word) | (T::Word, T::Float) => "bitcast",
            _ => {
                let w = self.coerce(v, T::Word);
                return self.coerce(w, to);
            }
        };
        self.val(to, &format!("{op} {} to {}", v.typed(), to.name()))
    }

    /// Calls a runtime function; its result, if any.
    fn call(&mut self, name: &str, args: &[V]) -> Result<Option<V>, String> {
        let (params, results) = *self
            .m
            .runtime
            .get(name)
            .ok_or_else(|| format!("no runtime function `{name}`"))?;
        if params.len() != args.len() {
            return Err(format!("`{name}` called with {} arguments", args.len()));
        }
        let mut list = Vec::new();
        for (v, k) in args.iter().zip(params) {
            let c = self.coerce(v.clone(), T::of_kind(*k));
            list.push(c.typed());
        }
        let args = list.join(", ");
        Ok(match results.first() {
            None => {
                self.ins(&format!("call void @{name}({args})"));
                None
            }
            Some(k) => {
                let t = T::of_kind(*k);
                Some(self.val(t, &format!("call {} @{name}({args})", t.name())))
            }
        })
    }

    fn call1(&mut self, name: &str, args: &[V]) -> Result<V, String> {
        self.call(name, args)?
            .ok_or_else(|| format!("`{name}` returns nothing"))
    }

    /// The address `offset` bytes into object `o`.
    fn at(&mut self, o: &V, offset: i64) -> V {
        let p = self.coerce(o.clone(), T::Ptr);
        if offset == 0 {
            return p;
        }
        self.val(
            T::Ptr,
            &format!("getelementptr i8, ptr {}, i64 {offset}", p.s),
        )
    }

    fn load_at(&mut self, o: &V, offset: i64, t: T) -> V {
        let p = self.at(o, offset);
        self.val(t, &format!("load {}, ptr {}", t.name(), p.s))
    }

    fn store_at(&mut self, o: &V, offset: i64, v: &V) {
        let p = self.at(o, offset);
        self.ins(&format!("store {}, ptr {}", v.typed(), p.s));
    }

    fn operand(&mut self, o: &Operand) -> V {
        match o {
            Operand::Local(l) => self.load(*l),
            Operand::Int(n) => self.int_const(*n),
            Operand::Float(x) => V::new(T::Float, format!("0x{:016X}", x.to_bits())),
            Operand::Bool(b) => V::new(T::Flag, if *b { "true" } else { "false" }),
            Operand::Unit => V::new(T::Flag, "false"),
            Operand::Str(s) => V::new(T::Ptr, self.m.string(s)),
            Operand::Null => V::new(T::Ptr, "null"),
        }
    }

    fn int_const(&mut self, n: i128) -> V {
        if (-(1i128 << 62)..(1i128 << 62)).contains(&n) {
            return V::word((n as i64) << 1);
        }
        let big = self.m.big(n);
        let addr = self.val(T::Word, &format!("ptrtoint ptr {big} to i64"));
        self.val(T::Word, &format!("add i64 {}, 1", addr.s))
    }

    /// An operand as a 64-bit slot.
    fn slot(&mut self, o: &Operand) -> V {
        let v = self.operand(o);
        self.coerce(v, T::Word)
    }

    /// An operand as an owned value: a counted local is retained (copied),
    /// or moved out of when this is its only read.
    fn owned(&mut self, o: &Operand) -> Result<V, String> {
        let v = self.operand(o);
        if let Operand::Local(l) = o {
            let ty = self.tys[*l];
            if self.movable[*l] && ty.is_counted() {
                self.clear(*l);
            } else {
                self.retain(v.clone(), ty)?;
            }
        }
        Ok(v)
    }

    /// Releases the locals among `operands` read for the last time.
    fn drop_last_reads(&mut self, operands: &[&Operand]) -> Result<(), String> {
        for o in operands {
            if let Operand::Local(l) = o
                && self.movable[*l]
                && self.tys[*l].is_counted()
            {
                let v = self.load(*l);
                self.release(v, self.tys[*l])?;
                self.clear(*l);
            }
        }
        Ok(())
    }

    fn retain(&mut self, v: V, ty: Ty) -> Result<(), String> {
        match ty {
            Ty::Int => self.if_big(v, "writ_int_retain"),
            t if t.is_heap() => self.count(v, true),
            _ => Ok(()),
        }
    }

    fn release(&mut self, v: V, ty: Ty) -> Result<(), String> {
        match ty {
            Ty::Int => self.if_big(v, "writ_int_release"),
            t if t.is_heap() => self.count(v, false),
            _ => Ok(()),
        }
    }

    /// Reference counting inline (the count is an object's first word):
    /// null and static objects (count 0) are skipped, and only the last
    /// release calls the runtime, which frees. Most calls were no-ops.
    fn count(&mut self, v: V, retain: bool) -> Result<(), String> {
        let p = self.coerce(v.clone(), T::Ptr);
        let (check, change, last, done) = (self.block(), self.block(), self.block(), self.block());
        let present = self.val(T::Flag, &format!("icmp ne ptr {}, null", p.s));
        self.cond_br(&present, &check, &done);
        self.start(&check);
        let rc = self.val(T::Word, &format!("load i64, ptr {}", p.s));
        let threshold = if retain { 0 } else { 1 };
        let counted = self.val(T::Flag, &format!("icmp sgt i64 {}, {threshold}", rc.s));
        self.cond_br(&counted, &change, if retain { &done } else { &last });
        self.start(&change);
        let op = if retain { "add" } else { "sub" };
        let next = self.val(T::Word, &format!("{op} i64 {}, 1", rc.s));
        self.ins(&format!("store i64 {}, ptr {}", next.s, p.s));
        self.br(&done);
        self.start(&last);
        if !retain {
            let free = self.block();
            let one = self.val(T::Flag, &format!("icmp eq i64 {}, 1", rc.s));
            self.cond_br(&one, &free, &done);
            self.start(&free);
            self.call("writ_release", &[v])?;
        }
        self.br(&done);
        self.start(&done);
        Ok(())
    }

    /// Whether the low bit of word `v` is set: a big integer.
    fn low_bit(&mut self, v: &V) -> V {
        let w = self.coerce(v.clone(), T::Word);
        let bit = self.val(T::Word, &format!("and i64 {}, 1", w.s));
        self.val(T::Flag, &format!("icmp ne i64 {}, 0", bit.s))
    }

    /// Calls the runtime's `name` on an `Int` word when it is a big integer.
    fn if_big(&mut self, v: V, name: &str) -> Result<(), String> {
        let (slow, done) = (self.block(), self.block());
        let big = self.low_bit(&v);
        self.cond_br(&big, &slow, &done);
        self.start(&slow);
        self.call(name, &[v])?;
        self.br(&done);
        self.start(&done);
        Ok(())
    }

    /// Assigns `v` to local `l`, releasing its old heap value.
    fn assign(&mut self, l: usize, v: V) -> Result<(), String> {
        let ty = self.tys[l];
        if ty.is_counted() {
            let old = self.load(l);
            self.store(l, v);
            self.release(old, ty)?;
        } else {
            self.store(l, v);
        }
        Ok(())
    }

    fn stmts(&mut self, stmts: &[Stmt]) -> Result<(), String> {
        for s in stmts {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), String> {
        match s {
            Stmt::Set(
                l,
                Rvalue::Runtime {
                    op:
                        op @ (RtOp::ListPush
                        | RtOp::ListSet
                        | RtOp::ListRemoveLast
                        | RtOp::MapInsert
                        | RtOp::SetInsert),
                    args,
                },
            ) if args.first() == Some(&Operand::Local(*l)) => {
                // `l = l.push(x)`: the collection is consumed, so it can grow in place.
                let mut values = vec![self.load(*l)];
                for a in &args[1..] {
                    values.push(self.slot(a));
                }
                let name = match op {
                    RtOp::ListPush => "writ_list_push_owned",
                    RtOp::ListSet => "writ_list_set_owned",
                    RtOp::ListRemoveLast => "writ_list_remove_last_owned",
                    RtOp::MapInsert => "writ_map_insert_owned",
                    _ => "writ_set_insert_owned",
                };
                let v = self.call1(name, &values)?;
                self.store(*l, v);
                self.drop_last_reads(&args[1..].iter().collect::<Vec<_>>())?;
            }
            Stmt::Set(
                l,
                Rvalue::Update {
                    obj: Operand::Local(o),
                    index,
                    value,
                    ..
                },
            ) if o == l => {
                // `l = l with { .. }`: the record is consumed, so it can change in place.
                let record = self.load(*l);
                let v = self.owned(value)?;
                let r = self.call1("writ_update", &[record, V::word(*index as i64), v])?;
                self.store(*l, r);
            }
            Stmt::Set(l, rv) => {
                let v = self.rvalue(rv, self.tys[*l])?;
                if !matches!(
                    rv,
                    Rvalue::Use(_)
                        | Rvalue::Call { .. }
                        | Rvalue::New { .. }
                        | Rvalue::Closure { .. }
                ) {
                    self.drop_last_reads(&rv.operands())?;
                }
                self.assign(*l, v)?;
                if self.unread[*l] && self.tys[*l].is_counted() {
                    let v = self.load(*l);
                    self.release(v, self.tys[*l])?;
                    self.clear(*l);
                }
            }
            Stmt::If { cond, then, els } => {
                let c = self.operand(cond);
                let c = self.coerce(c, T::Flag);
                let (t, e, merge) = (self.block(), self.block(), self.block());
                self.cond_br(&c, &t, &e);
                self.start(&t);
                self.stmts(then)?;
                self.br(&merge);
                self.start(&e);
                self.stmts(els)?;
                self.br(&merge);
                self.start(&merge);
            }
            Stmt::Loop { body, step } => {
                let (head, next, exit) = (self.block(), self.block(), self.block());
                self.br(&head);
                self.start(&head);
                self.loops.push((next.clone(), exit.clone()));
                self.stmts(body)?;
                self.br(&next);
                self.start(&next);
                self.stmts(step)?;
                self.loops.pop();
                self.br(&head);
                self.start(&exit);
            }
            Stmt::Break | Stmt::Continue => {
                let (next, exit) = self.loops.last().cloned().ok_or("`break` outside a loop")?;
                let target = if matches!(s, Stmt::Break) { exit } else { next };
                self.br(&target);
                self.dead();
            }
            Stmt::Return(o) => {
                let v = self.owned(o)?;
                self.assign(self.result, v)?;
                self.br("epilogue");
                self.dead();
            }
            Stmt::Fail { message, site } => self.fail(message, site)?,
            Stmt::Release(l) => {
                let v = self.load(*l);
                self.release(v, self.tys[*l])?;
                self.clear(*l);
            }
        }
        Ok(())
    }

    fn fail(&mut self, message: &[Part], site: &Site) -> Result<(), String> {
        for part in message {
            match part {
                Part::Text(t) => self.text(t)?,
                Part::Value(_, Ty::Obj(n))
                    if matches!(self.m.program.types[*n], ObjType::Cap { .. }) =>
                {
                    let ObjType::Cap { id } = &self.m.program.types[*n] else {
                        continue;
                    };
                    let shown = format!("<{}>", id.rsplit("::").next().unwrap_or(id));
                    self.text(&shown)?;
                }
                Part::Value(o, ty) => {
                    let v = self.operand(o);
                    match ty {
                        Ty::Int => self.call("writ_msg_int", &[v])?,
                        Ty::Float => self.call("writ_msg_float", &[v])?,
                        Ty::Bool => self.call("writ_msg_bool", &[v])?,
                        Ty::Unit => {
                            self.text("Unit")?;
                            None
                        }
                        Ty::Str | Ty::Obj(_) => self.call("writ_msg_obj", &[v])?,
                    };
                }
            }
        }
        if site.is_applied() {
            self.call("writ_fail_applied", &[])?;
        } else {
            let args = self.site_values(site);
            self.call("writ_fail", &args)?;
        }
        self.ins("unreachable");
        self.dead();
        Ok(())
    }

    /// A site as the runtime takes it: location text and length, module, span.
    fn site_values(&mut self, site: &Site) -> [V; 5] {
        let (ptr, len) = self.str_value(&site.location);
        [
            ptr,
            len,
            V::word(site.module as i64),
            V::word(site.span.lo as i64),
            V::word(site.span.hi as i64),
        ]
    }

    fn str_value(&mut self, s: &str) -> (V, V) {
        let data = self.m.bytes(s.as_bytes());
        (V::new(T::Ptr, data), V::word(s.len() as i64))
    }

    fn text(&mut self, t: &str) -> Result<(), String> {
        let (ptr, len) = self.str_value(t);
        self.call("writ_msg_text", &[ptr, len]).map(|_| ())
    }

    /// Fails at `site` with `message` when `cond` is true.
    fn fail_if(&mut self, cond: &V, message: &str, site: &Site) -> Result<(), String> {
        let (bad, ok) = (self.block(), self.block());
        self.cond_br(cond, &bad, &ok);
        self.start(&bad);
        self.fail(&[Part::Text(message.to_string())], site)?;
        self.br(&ok);
        self.start(&ok);
        Ok(())
    }

    /// The value of `rv`, owned, as a value of `want` (the local it goes to).
    fn rvalue(&mut self, rv: &Rvalue, want: Ty) -> Result<V, String> {
        Ok(match rv {
            Rvalue::Use(o) => self.owned(o)?,
            Rvalue::Not(o) => {
                let v = self.operand(o);
                let v = self.coerce(v, T::Flag);
                self.val(T::Flag, &format!("xor i1 {}, true", v.s))
            }
            Rvalue::Neg { ty, operand, .. } => {
                let v = self.operand(operand);
                if *ty == Ty::Float {
                    self.val(T::Float, &format!("fneg double {}", v.s))
                } else {
                    self.int_arith(Op::Sub, (V::word(0), Some(0)), (v, None), "writ_int_neg")?
                }
            }
            Rvalue::Binary {
                op,
                ty: Ty::Int,
                lhs,
                rhs,
                site,
            } => {
                let x = (self.operand(lhs), small(lhs));
                let y = (self.operand(rhs), small(rhs));
                self.int_op(*op, x, y, site)?
            }
            Rvalue::Binary {
                op, ty, lhs, rhs, ..
            } => {
                let (x, y) = (self.operand(lhs), self.operand(rhs));
                self.binary(*op, *ty, x, y)?
            }
            Rvalue::Call {
                func,
                args,
                site,
                back,
            } => self.user_call(*func, args, site, back)?,
            Rvalue::New {
                ty,
                variant,
                fields,
            } => self.new_obj(*ty, *variant, fields)?,
            Rvalue::Field { obj, ty, .. } if nullable(&self.m.program.types, *ty) => {
                let o = self.operand(obj);
                self.retain(o.clone(), Ty::Obj(*ty))?;
                self.coerce(o, T::Ptr)
            }
            Rvalue::Field {
                obj,
                ty,
                variant,
                index,
            } => {
                let o = self.operand(obj);
                let bits = self.load_at(&o, HEADER + 8 * *index as i64, T::Word);
                let field_ty = self.m.program.types[*ty]
                    .field(*variant, *index)
                    .ok_or("a field of something other than a record")?;
                self.retain(bits.clone(), field_ty)?;
                self.coerce(bits, lty(field_ty))
            }
            Rvalue::Tag(o) if matches!(o, Operand::Local(l) if matches!(self.tys[*l], Ty::Obj(t) if nullable(&self.m.program.types, t))) =>
            {
                let p = self.operand(o);
                let p = self.coerce(p, T::Ptr);
                let none = self.val(T::Flag, &format!("icmp eq ptr {}, null", p.s));
                let word = self.val(T::Word, &format!("zext i1 {} to i64", none.s));
                self.val(T::Word, &format!("shl i64 {}, 1", word.s))
            }
            Rvalue::Tag(o) | Rvalue::TypeId(o) => {
                let o = self.operand(o);
                let desc = self.load_at(&o, 8, T::Ptr);
                let offset = if matches!(rv, Rvalue::Tag(_)) { 8 } else { 64 };
                let n = self.load_at(&desc, offset, T::Word);
                self.val(T::Word, &format!("shl i64 {}, 1", n.s))
            }
            Rvalue::Runtime { op, args } => self.runtime(*op, args, want)?,
            Rvalue::Take { obj, index, .. } => {
                let record = self.operand(obj);
                self.call1("writ_take", &[record, V::word(*index as i64)])?
            }
            Rvalue::Update {
                obj, index, value, ..
            } => {
                let record = self.owned(obj)?;
                let v = self.owned(value)?;
                self.call1("writ_update", &[record, V::word(*index as i64), v])?
            }
            Rvalue::Closure { ty, func, captures } => {
                let desc = V::new(T::Ptr, self.m.desc(*ty, 0));
                let n = V::word(1 + captures.len() as i64);
                let o = self.call1("writ_alloc", &[desc, n])?;
                let callee = func_name(*func, &self.m.program.funcs[*func]);
                self.store_at(&o, HEADER, &V::new(T::Ptr, callee));
                for (i, c) in captures.iter().enumerate() {
                    let v = self.owned(c)?;
                    let bits = self.coerce(v, T::Word);
                    self.store_at(&o, HEADER + 8 * (i as i64 + 1), &bits);
                }
                o
            }
            Rvalue::CallClosure {
                closure,
                fn_ty,
                args,
                site,
            } => self.closure_call(closure, *fn_ty, args, site)?,
        })
    }

    /// Calls a closure's code with the closure itself, then the arguments.
    fn closure_call(
        &mut self,
        closure: &Operand,
        fn_ty: usize,
        args: &[Operand],
        site: &Site,
    ) -> Result<V, String> {
        let ObjType::Fn { params, ret } = self.m.program.types[fn_ty].clone() else {
            return Err("a call of something other than a function".into());
        };
        let c = self.owned(closure)?;
        let c = self.coerce(c, T::Ptr);
        let mut list = vec![c.typed()];
        for (a, p) in args.iter().zip(&params) {
            let v = self.owned(a)?;
            let v = self.coerce(v, lty(*p));
            list.push(v.typed());
        }
        let code = self.load_at(&c, HEADER, T::Ptr);
        // The callee may blame its preconditions on this call (`Site::applied`).
        let at = self.site_values(site);
        self.call("writ_apply_enter", &at)?;
        let before = self.enter_call(site)?;
        let t = lty(ret);
        let r = self.val(
            t,
            &format!("call {} {}({})", t.name(), code.s, list.join(", ")),
        );
        self.leave_call(&before);
        self.call("writ_apply_leave", &[])?;
        Ok(r)
    }

    fn binary(&mut self, op: Op, ty: Ty, x: V, y: V) -> Result<V, String> {
        Ok(match ty {
            Ty::Int => return Err("integer operations go through `int_op`".into()),
            Ty::Float => self.float_op(op, x, y)?,
            Ty::Bool | Ty::Unit => {
                let cc = if op == Op::Eq { "eq" } else { "ne" };
                let (x, y) = (self.coerce(x, T::Flag), self.coerce(y, T::Flag));
                self.val(T::Flag, &format!("icmp {cc} i1 {}, {}", x.s, y.s))
            }
            Ty::Str if op == Op::Add => self.call1("writ_str_concat", &[x, y])?,
            Ty::Str => {
                let c = self.call1("writ_str_cmp", &[x, y])?;
                self.val(T::Flag, &format!("icmp {} i64 {}, 0", int_cc(op), c.s))
            }
            Ty::Obj(_) => {
                let same = self.call1("writ_eq", &[x, y])?;
                let cc = if op == Op::Eq { "ne" } else { "eq" };
                self.val(T::Flag, &format!("icmp {cc} i64 {}, 0", same.s))
            }
        })
    }

    fn user_call(
        &mut self,
        func: usize,
        args: &[Operand],
        site: &Site,
        back: &[usize],
    ) -> Result<V, String> {
        let callee = &self.m.program.funcs[func];
        let param_tys: Vec<T> = callee
            .params
            .iter()
            .map(|p| lty(callee.locals[*p]))
            .collect();
        let out_tys: Vec<T> = callee.outs.iter().map(|o| lty(callee.locals[*o])).collect();
        let (ret, ret_t, name) = (ret_ty(callee), lty(callee.ret), func_name(func, callee));
        let mut list = Vec::new();
        for (a, t) in args.iter().zip(param_tys) {
            let v = self.owned(a)?;
            let v = self.coerce(v, t);
            list.push(v.typed());
        }
        let before = self.enter_call(site)?;
        let call = format!("call {ret} {name}({})", list.join(", "));
        let r = if out_tys.is_empty() {
            self.val(ret_t, &call)
        } else {
            let all = self.tmp();
            self.ins(&format!("{all} = {call}"));
            let r = self.val(ret_t, &format!("extractvalue {ret} {all}, 0"));
            for (i, (l, t)) in back.iter().zip(out_tys).enumerate() {
                let v = self.val(t, &format!("extractvalue {ret} {all}, {}", i + 1));
                self.assign(*l, v)?;
            }
            r
        };
        self.leave_call(&before);
        Ok(r)
    }

    /// Goes one call level deeper, failing at `site` past `MAX_DEPTH`; the
    /// depth before, which `leave_call` restores.
    fn enter_call(&mut self, site: &Site) -> Result<V, String> {
        let before = self.val(T::Word, "load i64, ptr @writ_depth");
        let deeper = self.val(T::Word, &format!("add i64 {}, 1", before.s));
        let too_deep = self.val(T::Flag, &format!("icmp sgt i64 {}, {MAX_DEPTH}", deeper.s));
        self.fail_if(&too_deep, "recursion too deep", site)?;
        self.ins(&format!("store i64 {}, ptr @writ_depth", deeper.s));
        Ok(before)
    }

    fn leave_call(&mut self, before: &V) {
        self.ins(&format!("store i64 {}, ptr @writ_depth", before.s));
    }

    fn new_obj(&mut self, ty: usize, variant: usize, fields: &[Operand]) -> Result<V, String> {
        if nullable(&self.m.program.types, ty) {
            return match fields.first() {
                Some(f) => {
                    let v = self.owned(f)?;
                    Ok(self.coerce(v, T::Ptr))
                }
                None => Ok(V::new(T::Ptr, "null")),
            };
        }
        if fields.is_empty() {
            return Ok(V::new(T::Ptr, self.m.unit(ty, variant)));
        }
        let desc = V::new(T::Ptr, self.m.desc(ty, variant));
        let o = self.call1("writ_alloc", &[desc, V::word(fields.len() as i64)])?;
        for (i, f) in fields.iter().enumerate() {
            let v = self.owned(f)?;
            let bits = self.coerce(v, T::Word);
            self.store_at(&o, HEADER + 8 * i as i64, &bits);
        }
        Ok(o)
    }

    fn desc_value(&mut self, ty: usize, variant: usize) -> V {
        V::new(T::Ptr, self.m.desc(ty, variant))
    }

    /// The `Some` descriptor and the static `None` of an `Option` type.
    fn option_parts(&mut self, opt: usize) -> (V, V) {
        if nullable(&self.m.program.types, opt) {
            return (V::new(T::Ptr, "null"), V::new(T::Ptr, "null"));
        }
        let some = self.desc_value(opt, 0);
        (some, V::new(T::Ptr, self.m.unit(opt, 1)))
    }

    /// `n` doubled: a count from the runtime as an `Int` word.
    fn small_int(&mut self, n: &V) -> V {
        self.val(T::Word, &format!("shl i64 {}, 1", n.s))
    }

    fn nonzero(&mut self, n: &V) -> V {
        self.val(T::Flag, &format!("icmp ne i64 {}, 0", n.s))
    }

    fn runtime(&mut self, op: RtOp, args: &[Operand], want: Ty) -> Result<V, String> {
        let values: Vec<V> = args.iter().map(|a| self.operand(a)).collect();
        // A capability is the first argument of its methods; most ignore it.
        let rest: Vec<V> = values.get(1..).unwrap_or(&[]).to_vec();
        let unit = V::new(T::Flag, "false");
        let slot = |g: &mut Self, i: usize| g.coerce(values[i].clone(), T::Word);
        Ok(match op {
            RtOp::Native { name, list } => {
                let mut args = values.clone();
                if let Some(list) = list {
                    args.push(self.desc_value(list, 0));
                }
                if want == Ty::Unit {
                    self.call(name, &args)?;
                    return Ok(unit);
                }
                let r = self.call1(name, &args)?;
                if want == Ty::Bool {
                    self.nonzero(&r)
                } else {
                    r
                }
            }
            RtOp::StrLen => {
                let n = self.call1("writ_str_len", &values)?;
                self.small_int(&n)
            }
            RtOp::StrToFloat(res) | RtOp::StrToInt(res) => {
                let (ok, err) = (self.desc_value(res, 0), self.desc_value(res, 1));
                let name = if matches!(op, RtOp::StrToInt(_)) {
                    "writ_str_to_int"
                } else {
                    "writ_str_to_float"
                };
                self.call1(name, &[values[0].clone(), ok, err])?
            }
            RtOp::StrCodes(list) | RtOp::StrChars(list) => {
                let desc = self.desc_value(list, 0);
                let name = if matches!(op, RtOp::StrCodes(_)) {
                    "writ_str_codes"
                } else {
                    "writ_str_chars"
                };
                self.call1(name, &[values[0].clone(), desc])?
            }
            RtOp::StrFromCodes(opt) => {
                let (some, none) = self.option_parts(opt);
                self.call1("writ_str_from_codes", &[values[0].clone(), some, none])?
            }
            RtOp::Display(ty) => {
                let bits = slot(self, 0);
                self.call1(
                    "writ_display",
                    &[V::word(i64::from(kind_in(&self.m.program.types, ty))), bits],
                )?
            }
            RtOp::Compare(ty) => {
                let (a, b) = (slot(self, 0), slot(self, 1));
                let c = self.call1(
                    "writ_compare",
                    &[V::word(i64::from(kind_in(&self.m.program.types, ty))), a, b],
                )?;
                self.small_int(&c)
            }
            RtOp::Hash(ty) => {
                let bits = slot(self, 0);
                let h = self.call1(
                    "writ_hash",
                    &[V::word(i64::from(kind_in(&self.m.program.types, ty))), bits],
                )?;
                self.small_int(&h)
            }
            RtOp::ListLen => {
                let n = self.call1("writ_list_len", &values)?;
                self.small_int(&n)
            }
            RtOp::ListAt => {
                // The index was checked to be in range, so it is a small Int.
                let index = self.val(T::Word, &format!("ashr i64 {}, 1", values[1].s));
                let bits = self.call1("writ_list_at", &[values[0].clone(), index])?;
                self.coerce(bits, lty(want))
            }
            RtOp::ListPush => {
                let item = slot(self, 1);
                self.call1("writ_list_push", &[values[0].clone(), item])?
            }
            RtOp::ListSet => {
                let item = slot(self, 2);
                self.call1(
                    "writ_list_set",
                    &[values[0].clone(), values[1].clone(), item],
                )?
            }
            RtOp::ListRemoveLast => self.call1("writ_list_remove_last", &values)?,
            RtOp::ListNew(ty) => {
                let desc = self.desc_value(ty, 0);
                self.call1("writ_list_new", &[desc, V::word(4)])?
            }
            RtOp::MapNew(ty) => {
                let desc = self.desc_value(ty, 0);
                self.call1("writ_map_new", &[desc])?
            }
            RtOp::MapGet(opt) => {
                let key = slot(self, 1);
                let (some, none) = self.option_parts(opt);
                self.call1("writ_map_get", &[values[0].clone(), key, some, none])?
            }
            RtOp::MapInsert | RtOp::MapRemove | RtOp::MapContains | RtOp::SetInsert => {
                let mut all = vec![values[0].clone()];
                for i in 1..values.len() {
                    all.push(slot(self, i));
                }
                let name = match op {
                    RtOp::MapInsert => "writ_map_insert",
                    RtOp::MapRemove => "writ_map_remove",
                    RtOp::MapContains => "writ_map_contains",
                    _ => "writ_set_insert",
                };
                let r = self.call1(name, &all)?;
                if op == RtOp::MapContains {
                    self.nonzero(&r)
                } else {
                    r
                }
            }
            RtOp::MapLen => {
                let n = self.call1("writ_map_len", &values)?;
                self.small_int(&n)
            }
            RtOp::MapColumn(which, list) => {
                let desc = self.desc_value(list, 0);
                self.call1(
                    "writ_map_column",
                    &[values[0].clone(), V::word(which), desc],
                )?
            }
            RtOp::SetOf(ty) => {
                let desc = self.desc_value(ty, 0);
                self.call1("writ_set_of", &[desc, values[0].clone()])?
            }
            RtOp::SetCombine(which) => self.call1(
                "writ_set_combine",
                &[values[0].clone(), values[1].clone(), V::word(which)],
            )?,
            RtOp::SetIsSubset => {
                let r = self.call1("writ_set_is_subset", &values)?;
                self.nonzero(&r)
            }
            RtOp::DataDescribe => self.call1("writ_data_describe", &values)?,
            RtOp::IntToFloat => self.call1("writ_int_to_float", &values)?,
            RtOp::FloatMath(name) => self.call1(name, &values)?,
            RtOp::FloatBits(code) => {
                let name = if code % 2 == 0 {
                    "writ_float_to_bits"
                } else {
                    "writ_float_from_bits"
                };
                self.call1(name, &[values[0].clone(), V::word(code)])?
            }
            RtOp::Bits(code) => self.call1(
                "writ_bits",
                &[V::word(code), values[0].clone(), values[1].clone()],
            )?,
            RtOp::FloatToInt(res) => {
                let (ok, err) = (self.desc_value(res, 0), self.desc_value(res, 1));
                self.call1("writ_float_to_int", &[values[0].clone(), ok, err])?
            }
            RtOp::BytesEmpty => self.call1("writ_bytes_empty", &[])?,
            RtOp::BytesOf => self.call1("writ_bytes_of", &values)?,
            RtOp::StrToBytes => self.call1("writ_str_to_bytes", &values)?,
            RtOp::BytesSlice => self.call1("writ_bytes_slice", &values)?,
            RtOp::BytesConcat => self.call1("writ_bytes_concat", &values)?,
            RtOp::BytesLen | RtOp::BytesAt => {
                let name = if op == RtOp::BytesLen {
                    "writ_bytes_len"
                } else {
                    "writ_bytes_at"
                };
                let n = self.call1(name, &values)?;
                self.small_int(&n)
            }
            RtOp::BytesToList(list) => {
                let desc = self.desc_value(list, 0);
                self.call1("writ_bytes_to_list", &[values[0].clone(), desc])?
            }
            RtOp::BytesToText(res) => {
                let Some(Ty::Obj(why)) = self.m.program.types[res].field(1, 0) else {
                    return Err("`to_text` without `Bytes.NotUtf8`".into());
                };
                let (ok, err, why) = (
                    self.desc_value(res, 0),
                    self.desc_value(res, 1),
                    self.desc_value(why, 0),
                );
                self.call1("writ_bytes_to_text", &[values[0].clone(), ok, err, why])?
            }
            RtOp::FsRead(res)
            | RtOp::FsReadBytes(res)
            | RtOp::FsWrite(res)
            | RtOp::FsList(res)
            | RtOp::FsRemove(res) => {
                let table = V::new(T::Ptr, self.m.table(false, res)?);
                let name = match op {
                    RtOp::FsRead(_) => "writ_fs_read",
                    RtOp::FsReadBytes(_) => "writ_fs_read_bytes",
                    RtOp::FsWrite(_) => "writ_fs_write",
                    RtOp::FsList(_) => "writ_fs_list",
                    _ => "writ_fs_remove",
                };
                let mut all = values.clone();
                all.push(table);
                self.call1(name, &all)?
            }
            RtOp::NetRequest { post, res } => {
                let table = V::new(T::Ptr, self.m.table(true, res)?);
                let (body, timeout) = if post {
                    (values[2].clone(), values[3].clone())
                } else {
                    (V::new(T::Ptr, "null"), values[2].clone())
                };
                self.call1(
                    "writ_net_request",
                    &[values[1].clone(), body, timeout, table],
                )?
            }
            RtOp::DbLoad(t) | RtOp::DbAll(t) => {
                let desc = self.desc_value(t, 0);
                if matches!(op, RtOp::DbLoad(_)) {
                    self.call1(
                        "writ_db_load",
                        &[values[1].clone(), values[2].clone(), desc],
                    )?
                } else {
                    let Some(Ty::Obj(list)) = self.m.program.types[t].field(0, 1) else {
                        return Err("`all` without a list".into());
                    };
                    let list_desc = self.desc_value(list, 0);
                    self.call1("writ_db_all", &[values[1].clone(), desc, list_desc])?
                }
            }
            RtOp::DbStore => self.call1("writ_db_store", &rest)?,
            RtOp::DbErase => self.call1("writ_db_erase", &rest)?,
            RtOp::SqlConnect => self.call1("writ_sql_connect", &rest)?,
            RtOp::SqlRun { raw, read_only } => {
                let mut all = values[..3].to_vec();
                all.push(if read_only {
                    V::word(2)
                } else {
                    values[3].clone()
                });
                all.push(V::word(i64::from(read_only)));
                for t in sql_types(&self.m.program.types, raw)? {
                    all.push(self.desc_value(t, 0));
                }
                for (t, variant) in sql_row_descs(&self.m.program.types, raw)? {
                    all.push(self.desc_value(t, variant));
                }
                self.call1("writ_sql_run", &all)?
            }
            RtOp::ProcessSpawn(raw) => {
                let mut all = values.clone();
                all.push(self.desc_value(raw, 0));
                self.call1("writ_process_spawn", &all)?
            }
            RtOp::ProcessStub => {
                self.call("writ_process_stub", &rest)?;
                unit
            }
            RtOp::NetSocket { func, raw } => match raw {
                Some(raw) => {
                    let mut all = rest.clone();
                    all.push(self.desc_value(raw, 0));
                    self.call1(func, &all)?
                }
                None => {
                    self.call(func, &rest)?;
                    unit
                }
            },
            RtOp::ListenAccept(res) => {
                let (opt, incoming) = listen_types(&self.m.program.types, res)?;
                let (ok, err) = (self.desc_value(res, 0), self.desc_value(res, 1));
                let (some, none) = self.option_parts(opt);
                let inc = self.desc_value(incoming, 0);
                self.call1(
                    "writ_listen_accept",
                    &[rest[0].clone(), ok, err, some, none, inc],
                )?
            }
            RtOp::ListenReply | RtOp::ListenInject => {
                let name = if op == RtOp::ListenReply {
                    "writ_listen_reply"
                } else {
                    "writ_listen_inject"
                };
                self.call(name, &rest)?;
                unit
            }
            RtOp::ListenReplies(list) => {
                let desc = self.desc_value(list, 0);
                self.call1("writ_listen_replies", &[desc])?
            }
            RtOp::NetStub => {
                self.call("writ_net_stub", &rest)?;
                unit
            }
            RtOp::FsInside => {
                let inside = self.call1("writ_fs_inside", &values)?;
                self.nonzero(&inside)
            }
            RtOp::FsWithin => self.call1("writ_fs_within", &values)?,
            RtOp::ConsolePrint | RtOp::ConsoleWrite | RtOp::ConsoleError => {
                let name = match op {
                    RtOp::ConsolePrint => "writ_console_print",
                    RtOp::ConsoleWrite => "writ_console_write",
                    _ => "writ_console_error",
                };
                self.call(name, &rest)?;
                unit
            }
            RtOp::ConsoleFeed | RtOp::EnvSet | RtOp::EnvSetArgs => {
                let name = match op {
                    RtOp::ConsoleFeed => "writ_console_feed",
                    RtOp::EnvSet => "writ_env_set",
                    _ => "writ_env_set_args",
                };
                self.call(name, &rest)?;
                unit
            }
            RtOp::ConsoleOutput => self.call1("writ_console_output", &[])?,
            RtOp::LogEmit => {
                self.call("writ_log_emit", &rest)?;
                unit
            }
            RtOp::LogEntries(list) => {
                let desc = self.desc_value(list, 0);
                self.call1("writ_log_entries", &[desc])?
            }
            RtOp::ConsoleErrors => self.call1("writ_console_errors", &[])?,
            RtOp::ConsoleReadLine(opt) => {
                let (some, none) = self.option_parts(opt);
                self.call1("writ_console_read_line", &[some, none])?
            }
            RtOp::EnvArgs(list) => {
                let desc = self.desc_value(list, 0);
                self.call1("writ_env_args", &[desc])?
            }
            RtOp::EnvGet(opt) => {
                let (some, none) = self.option_parts(opt);
                self.call1(
                    "writ_env_get",
                    &[values[0].clone(), values[1].clone(), some, none],
                )?
            }
            RtOp::EnvOnly => self.call1("writ_env_only", &values)?,
            RtOp::EnvVars(map) => {
                let desc = self.desc_value(map, 0);
                self.call1("writ_env_vars", &[values[0].clone(), desc])?
            }
            RtOp::ClockNow => {
                let ms = self.call1("writ_clock_now", &[])?;
                self.small_int(&ms)
            }
            RtOp::ClockSleep => {
                self.call("writ_clock_sleep", &rest)?;
                unit
            }
            RtOp::RandomInt => self.call1("writ_random_int", &rest)?,
            RtOp::Exit => {
                self.call("writ_exit", &values)?;
                unit
            }
            RtOp::MainError(ty) => {
                let bits = slot(self, 0);
                self.call(
                    "writ_main_error",
                    &[V::word(i64::from(kind_in(&self.m.program.types, ty))), bits],
                )?;
                unit
            }
        })
    }

    fn int_op(&mut self, op: Op, x: IntArg, y: IntArg, site: &Site) -> Result<V, String> {
        match op {
            Op::Add => self.int_arith(op, x, y, "writ_int_add"),
            Op::Sub => self.int_arith(op, x, y, "writ_int_sub"),
            Op::Mul => self.int_arith(op, x, y, "writ_int_mul"),
            Op::Div | Op::Rem => {
                if y.1.is_none_or(|n| n == 0) {
                    let zero = self.val(T::Flag, &format!("icmp eq i64 {}, 0", y.0.s));
                    self.fail_if(&zero, "division by zero", site)?;
                }
                let slow = if op == Op::Div {
                    "writ_int_div"
                } else {
                    "writ_int_rem"
                };
                self.int_arith(op, x, y, slow)
            }
            _ => self.int_compare(op, x, y),
        }
    }

    /// Whether the fast path cannot be taken: a word that may be a big
    /// integer has its low bit set. A small constant is never big.
    fn big_bit(&mut self, x: &IntArg, y: &IntArg, both: bool) -> V {
        let tags = match (x.1, y.1) {
            (Some(_), _) => y.0.clone(),
            (_, Some(_)) => x.0.clone(),
            _ => {
                let op = if both { "and" } else { "or" };
                self.val(T::Word, &format!("{op} i64 {}, {}", x.0.s, y.0.s))
            }
        };
        self.low_bit(&tags)
    }

    /// Integer arithmetic: inline on two small integers when the result fits
    /// a word, otherwise the runtime's `slow` function. The divisor of `Div`
    /// and `Rem` is not zero.
    fn int_arith(&mut self, op: Op, x: IntArg, y: IntArg, slow: &str) -> Result<V, String> {
        let (fast, slow_block, done) = (self.block(), self.block(), self.block());
        let big = self.big_bit(&x, &y, false);
        self.ins(&format!(
            "br i1 {}, label %{slow_block}, label %{fast}, !prof !0",
            big.s
        ));
        self.start(&fast);
        let (a, b) = (x.0.s.clone(), y.0.s.clone());
        // On words 2n and 2m: 2n + 2m = 2(n + m), (2n >> 1) * 2m = 2nm,
        // 2n / 2m = n / m (then doubled) and 2n % 2m = 2(n % m).
        let checked = |g: &mut Self, name: &str, p: &str, q: &str| {
            let pair = g.tmp();
            g.ins(&format!(
                "{pair} = call {{ i64, i1 }} @llvm.{name}.with.overflow.i64(i64 {p}, i64 {q})"
            ));
            let v = g.val(T::Word, &format!("extractvalue {{ i64, i1 }} {pair}, 0"));
            let o = g.val(T::Flag, &format!("extractvalue {{ i64, i1 }} {pair}, 1"));
            (v, o)
        };
        let (v, overflow) = match op {
            Op::Add => checked(self, "sadd", &a, &b),
            Op::Sub => checked(self, "ssub", &a, &b),
            Op::Mul => {
                let n = self.val(T::Word, &format!("ashr i64 {a}, 1"));
                checked(self, "smul", &n.s, &b)
            }
            Op::Div => {
                let q = self.val(T::Word, &format!("sdiv i64 {a}, {b}"));
                checked(self, "sadd", &q.s, &q.s)
            }
            _ => {
                let r = self.val(T::Word, &format!("srem i64 {a}, {b}"));
                (r, V::new(T::Flag, "false"))
            }
        };
        self.ins(&format!(
            "br i1 {}, label %{slow_block}, label %{done}, !prof !0",
            overflow.s
        ));
        self.start(&slow_block);
        let s = if slow == "writ_int_neg" {
            self.call1(slow, &[y.0])?
        } else {
            self.call1(slow, &[x.0, y.0])?
        };
        self.br(&done);
        self.start(&done);
        Ok(self.val(
            T::Word,
            &format!("phi i64 [ {}, %{fast} ], [ {}, %{slow_block} ]", v.s, s.s),
        ))
    }

    /// An integer comparison: of the words directly unless both (for an
    /// equality) or either (for an order) are big integers. Values are
    /// normalised, so a big integer never equals a small one.
    fn int_compare(&mut self, op: Op, x: IntArg, y: IntArg) -> Result<V, String> {
        let cc = int_cc(op);
        let equality = matches!(op, Op::Eq | Op::Ne);
        if equality && (x.1.is_some() || y.1.is_some()) {
            return Ok(self.val(T::Flag, &format!("icmp {cc} i64 {}, {}", x.0.s, y.0.s)));
        }
        let (fast, slow, done) = (self.block(), self.block(), self.block());
        let big = self.big_bit(&x, &y, equality);
        self.ins(&format!(
            "br i1 {}, label %{slow}, label %{fast}, !prof !0",
            big.s
        ));
        self.start(&fast);
        let v = self.val(T::Flag, &format!("icmp {cc} i64 {}, {}", x.0.s, y.0.s));
        self.br(&done);
        self.start(&slow);
        let c = self.call1("writ_int_cmp", &[x.0, y.0])?;
        let s = self.val(T::Flag, &format!("icmp {cc} i64 {}, 0", c.s));
        self.br(&done);
        self.start(&done);
        Ok(self.val(
            T::Flag,
            &format!("phi i1 [ {}, %{fast} ], [ {}, %{slow} ]", v.s, s.s),
        ))
    }

    fn float_op(&mut self, op: Op, x: V, y: V) -> Result<V, String> {
        let arith = match op {
            Op::Add => Some("fadd"),
            Op::Sub => Some("fsub"),
            Op::Mul => Some("fmul"),
            Op::Div => Some("fdiv"),
            Op::Rem => return self.call1("fmod", &[x, y]),
            _ => None,
        };
        if let Some(a) = arith {
            return Ok(self.val(T::Float, &format!("{a} double {}, {}", x.s, y.s)));
        }
        let cc = match op {
            Op::Eq => "oeq",
            Op::Ne => "une",
            Op::Lt => "olt",
            Op::Le => "ole",
            Op::Gt => "ogt",
            _ => "oge",
        };
        Ok(self.val(T::Flag, &format!("fcmp {cc} double {}, {}", x.s, y.s)))
    }
}

/// The signed integer condition of a comparison.
fn int_cc(op: Op) -> &'static str {
    match op {
        Op::Eq => "eq",
        Op::Ne => "ne",
        Op::Lt => "slt",
        Op::Le => "sle",
        Op::Gt => "sgt",
        _ => "sge",
    }
}
