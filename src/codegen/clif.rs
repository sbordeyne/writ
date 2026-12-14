//! Cranelift backend: Writ IR to a native object file for the host. The
//! object calls the C runtime (`runtime.c`) for heap values, messages and
//! capabilities; it exports `writ_entry(n)`, which runs entry point n.
//!
//! A heap value is a pointer to `{ count, descriptor, slots... }`. Every field
//! takes one 64-bit slot. Descriptors, string literals and unit variants are
//! static data in the object. Reference counts follow the rule in `ir.rs`.
//!
//! An `Int` is a word: `n << 1` for a small integer (-2^62 <= n < 2^62), or a
//! big integer object's address plus 1. Arithmetic on small integers is
//! inline; anything else calls the runtime's big integer functions.

use super::ir::{
    Func, MAX_DEPTH, ObjType, Op, Operand, Part, Program, RtOp, Rvalue, Site, Stmt, Ty,
    add_releases, movable, unread,
};
use cranelift_codegen::Context;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, FuncRef, InstBuilder, MemFlagsData, Signature, TrapCode, Type, UserFuncName,
    Value, types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module, default_libcall_names};
use cranelift_object::{ObjectBuilder, ObjectModule};
use std::collections::HashMap;

/// Bytes before an object's first slot: the count and the descriptor.
const HEADER: i32 = 16;

/// The runtime functions and data the generated code uses, by name.
struct Runtime {
    funcs: HashMap<&'static str, FuncId>,
    depth: DataId,
    string_desc: DataId,
    big_desc: DataId,
}

/// Name, parameter kinds and result kinds: `i` is i64, `f` f64, `p` a pointer.
pub(super) const RUNTIME_FUNCS: &[(&str, &[char], &[char])] = &[
    ("writ_msg_text", &['p', 'i'], &[]),
    ("writ_msg_int", &['i'], &[]),
    ("writ_msg_float", &['f'], &[]),
    ("writ_msg_bool", &['i'], &[]),
    ("writ_msg_obj", &['p'], &[]),
    ("writ_fail", &['p', 'i', 'i', 'i', 'i'], &[]),
    ("writ_fail_applied", &[], &[]),
    ("writ_apply_enter", &['p', 'i', 'i', 'i', 'i'], &[]),
    ("writ_apply_leave", &[], &[]),
    ("fmod", &['f', 'f'], &['f']),
    ("sqrt", &['f'], &['f']),
    ("exp", &['f'], &['f']),
    ("log", &['f'], &['f']),
    ("log10", &['f'], &['f']),
    ("sin", &['f'], &['f']),
    ("cos", &['f'], &['f']),
    ("tan", &['f'], &['f']),
    ("asin", &['f'], &['f']),
    ("acos", &['f'], &['f']),
    ("atan", &['f'], &['f']),
    ("atan2", &['f', 'f'], &['f']),
    ("pow", &['f', 'f'], &['f']),
    ("floor", &['f'], &['f']),
    ("ceil", &['f'], &['f']),
    ("round", &['f'], &['f']),
    ("writ_float_to_int", &['f', 'p', 'p'], &['p']),
    ("writ_bits", &['i', 'i', 'i'], &['i']),
    ("writ_float_to_bits", &['f', 'i'], &['i']),
    ("writ_float_from_bits", &['i', 'i'], &['f']),
    ("writ_alloc", &['p', 'i'], &['p']),
    ("writ_retain", &['p'], &[]),
    ("writ_release", &['p'], &[]),
    ("writ_str_concat", &['p', 'p'], &['p']),
    ("writ_str_cmp", &['p', 'p'], &['i']),
    ("writ_str_position", &['p', 'p'], &['i']),
    ("writ_bytes_position", &['p', 'p'], &['i']),
    ("writ_list_join", &['p', 'p'], &['p']),
    ("writ_json_quote", &['p'], &['p']),
    ("writ_json_compact", &['p'], &['p']),
    ("writ_http_head", &['p', 'p'], &['p']),
    ("writ_tasks_cores", &[], &['i']),
    ("writ_tasks_forking", &[], &['i']),
    ("writ_tasks_fork", &[], &['i']),
    ("writ_tasks_deliver", &['p'], &[]),
    ("writ_tasks_collect", &['i'], &['p']),
    ("writ_tasks_status", &['i'], &['i']),
    ("writ_listen_spread", &['p', 'i', 'i'], &['i']),
    ("writ_str_starts_with", &['p', 'p'], &['i']),
    ("writ_str_ends_with", &['p', 'p'], &['i']),
    ("writ_str_slice", &['p', 'i', 'i'], &['p']),
    ("writ_str_split", &['p', 'p', 'p'], &['p']),
    ("writ_str_lines", &['p', 'p'], &['p']),
    ("writ_str_trim", &['p'], &['p']),
    ("writ_str_trim_start", &['p'], &['p']),
    ("writ_str_trim_end", &['p'], &['p']),
    ("writ_str_replace", &['p', 'p', 'p'], &['p']),
    ("writ_str_to_upper", &['p'], &['p']),
    ("writ_str_to_lower", &['p'], &['p']),
    ("writ_str_eq_ignore_case", &['p', 'p'], &['i']),
    ("writ_str_len", &['p'], &['i']),
    ("writ_display", &['i', 'i'], &['p']),
    ("writ_compare", &['i', 'i', 'i'], &['i']),
    ("writ_eq", &['p', 'p'], &['i']),
    ("writ_list_new", &['p', 'i'], &['p']),
    ("writ_list_len", &['p'], &['i']),
    ("writ_list_at", &['p', 'i'], &['i']),
    ("writ_list_push", &['p', 'i'], &['p']),
    ("writ_list_push_owned", &['p', 'i'], &['p']),
    ("writ_list_set", &['p', 'i', 'i'], &['p']),
    ("writ_list_set_owned", &['p', 'i', 'i'], &['p']),
    ("writ_list_remove_last", &['p'], &['p']),
    ("writ_list_remove_last_owned", &['p'], &['p']),
    ("writ_update", &['p', 'i', 'i'], &['p']),
    ("writ_take", &['p', 'i'], &['i']),
    ("writ_map_new", &['p'], &['p']),
    ("writ_map_get", &['p', 'i', 'p', 'p'], &['p']),
    ("writ_map_insert", &['p', 'i', 'i'], &['p']),
    ("writ_map_insert_owned", &['p', 'i', 'i'], &['p']),
    ("writ_map_remove", &['p', 'i'], &['p']),
    ("writ_map_contains", &['p', 'i'], &['i']),
    ("writ_map_len", &['p'], &['i']),
    ("writ_map_column", &['p', 'i', 'p'], &['p']),
    ("writ_set_of", &['p', 'p'], &['p']),
    ("writ_set_insert", &['p', 'i'], &['p']),
    ("writ_set_insert_owned", &['p', 'i'], &['p']),
    ("writ_set_combine", &['p', 'p', 'i'], &['p']),
    ("writ_set_is_subset", &['p', 'p'], &['i']),
    ("writ_hash", &['i', 'i'], &['i']),
    ("writ_data_describe", &['p'], &['p']),
    ("writ_int_to_float", &['i'], &['f']),
    ("writ_bytes_empty", &[], &['p']),
    ("writ_bytes_of", &['p'], &['p']),
    ("writ_str_to_bytes", &['p'], &['p']),
    ("writ_bytes_len", &['p'], &['i']),
    ("writ_bytes_at", &['p', 'i'], &['i']),
    ("writ_bytes_slice", &['p', 'i', 'i'], &['p']),
    ("writ_bytes_concat", &['p', 'p'], &['p']),
    ("writ_bytes_to_list", &['p', 'p'], &['p']),
    ("writ_bytes_to_text", &['p', 'p', 'p', 'p'], &['p']),
    ("writ_log_emit", &['i', 'p', 'p'], &[]),
    ("writ_log_entries", &['p'], &['p']),
    ("writ_console_print", &['p'], &[]),
    ("writ_console_write", &['p'], &[]),
    ("writ_console_error", &['p'], &[]),
    ("writ_console_read_line", &['p', 'p'], &['p']),
    ("writ_console_feed", &['p'], &[]),
    ("writ_console_output", &[], &['p']),
    ("writ_console_errors", &[], &['p']),
    ("writ_env_set", &['p', 'p'], &[]),
    ("writ_env_set_args", &['p'], &[]),
    ("writ_env_args", &['p'], &['p']),
    ("writ_env_get", &['p', 'p', 'p', 'p'], &['p']),
    ("writ_env_only", &['p', 'p'], &['p']),
    ("writ_env_vars", &['p', 'p'], &['p']),
    ("writ_clock_now", &[], &['i']),
    ("writ_clock_sleep", &['i'], &[]),
    ("writ_fs_read", &['p', 'p', 'p'], &['p']),
    ("writ_fs_read_bytes", &['p', 'p', 'p'], &['p']),
    ("writ_fs_write", &['p', 'p', 'p', 'p'], &['p']),
    ("writ_fs_list", &['p', 'p', 'p'], &['p']),
    ("writ_fs_remove", &['p', 'p', 'p'], &['p']),
    ("writ_fs_inside", &['p', 'p'], &['i']),
    ("writ_net_request", &['p', 'p', 'i', 'p'], &['p']),
    ("writ_net_stub", &['p', 'p'], &[]),
    (
        "writ_process_spawn",
        &['p', 'p', 'p', 'p', 'p', 'p', 'i', 'p'],
        &['p'],
    ),
    ("writ_process_stub", &['p', 'p'], &[]),
    ("writ_net_lookup", &['p', 'p'], &['p']),
    ("writ_net_open", &['p', 'i', 'i', 'p'], &['p']),
    ("writ_net_transmit", &['i', 'p', 'i', 'p'], &['p']),
    ("writ_net_take", &['i', 'i', 'i', 'p'], &['p']),
    ("writ_net_sent", &['i', 'p'], &['p']),
    ("writ_net_shut", &['i'], &[]),
    ("writ_net_script", &['p', 'i', 'p'], &[]),
    ("writ_net_stub_lookup", &['p', 'p'], &[]),
    (
        "writ_listen_accept",
        &['i', 'p', 'p', 'p', 'p', 'p'],
        &['p'],
    ),
    ("writ_listen_reply", &['i', 'p'], &[]),
    ("writ_listen_inject", &['i', 'p'], &[]),
    ("writ_listen_replies", &['p'], &['p']),
    ("writ_db_load", &['p', 'p', 'p'], &['p']),
    ("writ_db_all", &['p', 'p', 'p'], &['p']),
    ("writ_db_store", &['p', 'p', 'p'], &['p']),
    ("writ_db_erase", &['p', 'p'], &['p']),
    ("writ_sql_connect", &['p'], &['p']),
    (
        "writ_sql_run",
        &[
            'p', 'p', 'p', 'i', 'i', 'p', 'p', 'p', 'p', 'p', 'p', 'p', 'p', 'p', 'p', 'p', 'p',
            'p', 'p',
        ],
        &['p'],
    ),
    ("writ_fs_within", &['p', 'p'], &['p']),
    ("writ_random_int", &['i', 'i'], &['i']),
    ("writ_exit", &['i'], &[]),
    ("writ_int_add", &['i', 'i'], &['i']),
    ("writ_int_sub", &['i', 'i'], &['i']),
    ("writ_int_mul", &['i', 'i'], &['i']),
    ("writ_int_div", &['i', 'i'], &['i']),
    ("writ_int_rem", &['i', 'i'], &['i']),
    ("writ_int_neg", &['i'], &['i']),
    ("writ_int_cmp", &['i', 'i'], &['i']),
    ("writ_int_retain", &['i'], &[]),
    ("writ_int_release", &['i'], &[]),
    ("writ_str_to_int", &['p', 'p', 'p'], &['p']),
    ("writ_str_chars", &['p', 'p'], &['p']),
    ("writ_str_to_float", &['p', 'p', 'p'], &['p']),
    ("writ_str_codes", &['p', 'p'], &['p']),
    ("writ_str_from_codes", &['p', 'p', 'p'], &['p']),
    ("writ_main_error", &['i', 'i'], &[]),
];

struct Backend<'p> {
    module: ObjectModule,
    runtime: Runtime,
    program: &'p Program,
    funcs: Vec<FuncId>,
    /// Plain byte strings (messages, names), by content.
    bytes: HashMap<Vec<u8>, DataId>,
    /// Static string objects, by content.
    strings: HashMap<String, DataId>,
    /// Descriptors by (type, variant).
    descs: HashMap<(usize, usize), DataId>,
    /// Static objects of variants without fields, by (type, variant).
    units: HashMap<(usize, usize), DataId>,
    /// Static big integers for literals that do not fit a word.
    bigs: HashMap<i128, DataId>,
    /// The descriptors each `Fs` result type is built with, by result type.
    fs_tables: HashMap<usize, DataId>,
    /// The same for `Net` results.
    net_tables: HashMap<usize, DataId>,
    ptr: Type,
}

/// Compiles `program` for the host machine.
pub fn object(program: &Program) -> Result<Vec<u8>, String> {
    let mut flags = settings::builder();
    let set = |flags: &mut settings::Builder, k: &str, v: &str| {
        flags
            .set(k, v)
            .map_err(|e| format!("cranelift setting {k}: {e}"))
    };
    set(&mut flags, "opt_level", "speed")?;
    set(&mut flags, "is_pic", "true")?;
    let isa = cranelift_native::builder()
        .map_err(|e| format!("this machine is not supported by Cranelift: {e}"))?
        .finish(settings::Flags::new(flags))
        .map_err(|e| format!("cannot configure Cranelift: {e}"))?;
    let builder = ObjectBuilder::new(isa, "writ", default_libcall_names())
        .map_err(|e| format!("cannot create the object file: {e}"))?;
    let mut module = ObjectModule::new(builder);
    let ptr = module.target_config().pointer_type();
    let runtime = declare_runtime(&mut module, ptr)?;
    let mut backend = Backend {
        module,
        runtime,
        program,
        funcs: Vec::new(),
        bytes: HashMap::new(),
        strings: HashMap::new(),
        descs: HashMap::new(),
        units: HashMap::new(),
        bigs: HashMap::new(),
        fs_tables: HashMap::new(),
        net_tables: HashMap::new(),
        ptr,
    };
    for (i, f) in program.funcs.iter().enumerate() {
        let sig = backend.signature(f);
        let id = backend
            .module
            .declare_function(
                &format!("writ_{i}_{}", symbol(&f.name)),
                Linkage::Local,
                &sig,
            )
            .map_err(|e| e.to_string())?;
        backend.funcs.push(id);
    }
    let mut ctx = backend.module.make_context();
    let mut fcx = FunctionBuilderContext::new();
    for (i, f) in program.funcs.iter().enumerate() {
        ctx.func.signature = backend.signature(f);
        ctx.func.name = UserFuncName::user(0, i as u32);
        backend.function(&mut ctx, &mut fcx, f)?;
        let id = backend.funcs[i];
        backend
            .module
            .define_function(id, &mut ctx)
            .map_err(|e| format!("Cranelift rejected `{}`: {e:?}", f.name))?;
        backend.module.clear_context(&mut ctx);
    }
    backend.entry(&mut ctx, &mut fcx, &program.entries)?;
    let product = backend.module.finish();
    product.emit().map_err(|e| e.to_string())
}

pub(super) fn symbol(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn declare_runtime(module: &mut ObjectModule, ptr: Type) -> Result<Runtime, String> {
    let mut funcs = HashMap::new();
    let ty = |k: &char| match k {
        'f' => types::F64,
        'p' => ptr,
        _ => types::I64,
    };
    for (name, params, results) in RUNTIME_FUNCS {
        let mut sig = module.make_signature();
        sig.params
            .extend(params.iter().map(|k| AbiParam::new(ty(k))));
        sig.returns
            .extend(results.iter().map(|k| AbiParam::new(ty(k))));
        let id = module
            .declare_function(name, Linkage::Import, &sig)
            .map_err(|e| e.to_string())?;
        funcs.insert(*name, id);
    }
    let data = |module: &mut ObjectModule, name: &str| {
        module
            .declare_data(name, Linkage::Import, true, false)
            .map_err(|e| e.to_string())
    };
    Ok(Runtime {
        funcs,
        depth: data(module, "writ_depth")?,
        string_desc: data(module, "writ_string_desc")?,
        big_desc: data(module, "writ_big_desc")?,
    })
}

/// The runtime's letter for a field of this type.
pub(super) fn kind(t: Ty) -> u8 {
    match t {
        Ty::Int => b'i',
        Ty::Float => b'f',
        Ty::Bool => b'b',
        Ty::Unit => b'u',
        Ty::Str | Ty::Obj(_) => b'h',
    }
}

/// True when values of type `t` are an `Option` kept off the heap (D197): `Some(x)` is `x`
/// itself and `None` is null. That holds when the payload is a heap value that is never null
/// (not a capability, which may be, nor another such option).
pub(super) fn nullable(types: &[ObjType], t: usize) -> bool {
    let ObjType::Data { def, variants, .. } = &types[t] else {
        return false;
    };
    if def != "std.prelude::Option" || variants.len() != 2 || variants[0].fields.len() != 1 {
        return false;
    }
    match variants[0].fields[0].1 {
        Ty::Str => true,
        Ty::Obj(p) => !matches!(types[p], ObjType::Cap { .. }) && !nullable(types, p),
        _ => false,
    }
}

/// The runtime's field kind for `t`: `kind`, or `o` for a nullable option.
pub(super) fn kind_in(types: &[ObjType], t: Ty) -> u8 {
    match t {
        Ty::Obj(n) if nullable(types, n) => b'o',
        _ => kind(t),
    }
}

impl Backend<'_> {
    fn clif_ty(&self, t: Ty) -> Type {
        match t {
            Ty::Int => types::I64,
            Ty::Float => types::F64,
            Ty::Bool | Ty::Unit => types::I8,
            Ty::Str | Ty::Obj(_) => self.ptr,
        }
    }

    fn signature(&self, f: &Func) -> Signature {
        let mut sig = self.module.make_signature();
        for p in &f.params {
            sig.params.push(AbiParam::new(self.clif_ty(f.locals[*p])));
        }
        sig.returns.push(AbiParam::new(self.clif_ty(f.ret)));
        for o in &f.outs {
            sig.returns.push(AbiParam::new(self.clif_ty(f.locals[*o])));
        }
        sig
    }

    fn data(&mut self, name: String, contents: DataDescription) -> Result<DataId, String> {
        let id = self
            .module
            .declare_data(&name, Linkage::Local, false, false)
            .map_err(|e| e.to_string())?;
        self.module
            .define_data(id, &contents)
            .map_err(|e| e.to_string())?;
        Ok(id)
    }

    /// Raw bytes in the object, for messages and names.
    fn bytes(&mut self, b: &[u8]) -> Result<DataId, String> {
        if let Some(id) = self.bytes.get(b) {
            return Ok(*id);
        }
        let mut d = DataDescription::new();
        // A trailing NUL keeps an empty string a valid, distinct symbol.
        let mut contents = b.to_vec();
        contents.push(0);
        d.define(contents.into_boxed_slice());
        let id = self.data(format!("writ_bytes_{}", self.bytes.len()), d)?;
        self.bytes.insert(b.to_vec(), id);
        Ok(id)
    }

    /// A static string object for a literal.
    fn string(&mut self, s: &str) -> Result<DataId, String> {
        if let Some(id) = self.strings.get(s) {
            return Ok(*id);
        }
        let mut contents = Vec::new();
        contents.extend((-1i64).to_le_bytes());
        contents.extend(0i64.to_le_bytes());
        contents.extend((s.len() as i64).to_le_bytes());
        contents.extend(s.as_bytes());
        while contents.len() % 8 != 0 {
            contents.push(0);
        }
        let mut d = DataDescription::new();
        d.define(contents.into_boxed_slice());
        d.set_align(8);
        let desc = self
            .module
            .declare_data_in_data(self.runtime.string_desc, &mut d);
        d.write_data_addr(8, desc, 0);
        let id = self.data(format!("writ_string_{}", self.strings.len()), d)?;
        self.strings.insert(s.to_string(), id);
        Ok(id)
    }

    /// A static big integer object for a literal beyond a word.
    fn big(&mut self, n: i128) -> Result<DataId, String> {
        if let Some(id) = self.bigs.get(&n) {
            return Ok(*id);
        }
        let mut mag = n.unsigned_abs();
        let mut limbs = Vec::new();
        while mag > 0 {
            limbs.push(mag as u32);
            mag >>= 32;
        }
        let count = limbs.len() as i64;
        let mut contents = Vec::new();
        contents.extend((-1i64).to_le_bytes());
        contents.extend(0i64.to_le_bytes());
        contents.extend((if n < 0 { -count } else { count }).to_le_bytes());
        for l in limbs {
            contents.extend(l.to_le_bytes());
        }
        while contents.len() % 8 != 0 {
            contents.push(0);
        }
        let mut d = DataDescription::new();
        d.define(contents.into_boxed_slice());
        d.set_align(8);
        let desc = self
            .module
            .declare_data_in_data(self.runtime.big_desc, &mut d);
        d.write_data_addr(8, desc, 0);
        let id = self.data(format!("writ_big_{}", self.bigs.len()), d)?;
        self.bigs.insert(n, id);
        Ok(id)
    }

    /// The runtime's `fs_types` table for the result type `res`.
    fn fs_table(&mut self, res: usize) -> Result<DataId, String> {
        if let Some(id) = self.fs_tables.get(&res) {
            return Ok(*id);
        }
        let id = self.table(
            format!("writ_fs_types_{res}"),
            fs_table_descs(&self.program.types, res)?,
        )?;
        self.fs_tables.insert(res, id);
        Ok(id)
    }

    /// The runtime's `net_types` table for the result type `res`.
    fn net_table(&mut self, res: usize) -> Result<DataId, String> {
        if let Some(id) = self.net_tables.get(&res) {
            return Ok(*id);
        }
        let id = self.table(
            format!("writ_net_types_{res}"),
            net_table_descs(&self.program.types, res)?,
        )?;
        self.net_tables.insert(res, id);
        Ok(id)
    }

    /// A table of descriptor addresses; `None` leaves a null slot.
    fn table(
        &mut self,
        name: String,
        descs: Vec<Option<(usize, usize)>>,
    ) -> Result<DataId, String> {
        let mut d = DataDescription::new();
        d.define(vec![0u8; 8 * descs.len()].into_boxed_slice());
        d.set_align(8);
        for (i, slot) in descs.into_iter().enumerate() {
            if let Some((ty, variant)) = slot {
                let id = self.desc(ty, variant)?;
                let gv = self.module.declare_data_in_data(id, &mut d);
                d.write_data_addr(8 * i as u32, gv, 0);
            }
        }
        self.data(name, d)
    }

    /// The descriptor of `ty`'s variant `variant` (0 for records and lists).
    fn desc(&mut self, ty: usize, variant: usize) -> Result<DataId, String> {
        if let Some(id) = self.descs.get(&(ty, variant)) {
            return Ok(*id);
        }
        let DescParts {
            kind: kind_no,
            name,
            kinds,
            names,
            positional,
            nfields,
        } = desc_parts(&self.program.types, ty, variant);
        let name_id = self.bytes(name.as_bytes())?;
        let kinds_id = self.bytes(&kinds)?;
        let names_id = self.bytes(&names)?;
        let mut contents = Vec::new();
        let words = [
            kind_no,
            variant as i64,
            0,
            name.len() as i64,
            nfields as i64,
            0,
            0,
            i64::from(positional),
            ty as i64,
        ];
        for word in words {
            contents.extend(word.to_le_bytes());
        }
        let mut d = DataDescription::new();
        d.define(contents.into_boxed_slice());
        d.set_align(8);
        for (offset, id) in [(16, name_id), (40, kinds_id), (48, names_id)] {
            let gv = self.module.declare_data_in_data(id, &mut d);
            d.write_data_addr(offset, gv, 0);
        }
        let id = self.data(format!("writ_desc_{ty}_{variant}"), d)?;
        self.descs.insert((ty, variant), id);
        Ok(id)
    }

    /// The static object of a variant without fields.
    fn unit(&mut self, ty: usize, variant: usize) -> Result<DataId, String> {
        if let Some(id) = self.units.get(&(ty, variant)) {
            return Ok(*id);
        }
        let desc = self.desc(ty, variant)?;
        let mut contents = Vec::new();
        contents.extend((-1i64).to_le_bytes());
        contents.extend(0i64.to_le_bytes());
        let mut d = DataDescription::new();
        d.define(contents.into_boxed_slice());
        d.set_align(8);
        let gv = self.module.declare_data_in_data(desc, &mut d);
        d.write_data_addr(8, gv, 0);
        let id = self.data(format!("writ_unit_{ty}_{variant}"), d)?;
        self.units.insert((ty, variant), id);
        Ok(id)
    }

    fn function(
        &mut self,
        ctx: &mut Context,
        fcx: &mut FunctionBuilderContext,
        f: &Func,
    ) -> Result<(), String> {
        let mut released = f.clone();
        add_releases(&mut released);
        let f = &released;
        let b = FunctionBuilder::new(&mut ctx.func, fcx);
        let mut g = Gen {
            backend: self,
            b,
            vars: Vec::new(),
            var_tys: f.locals.clone(),
            loops: Vec::new(),
            epilogue: None,
            result: f.result,
            refs: HashMap::new(),
            movable: movable(f),
            unread: unread(f),
        };
        g.vars = f
            .locals
            .iter()
            .map(|t| {
                let ty = g.backend.clif_ty(*t);
                g.b.declare_var(ty)
            })
            .collect();
        let entry = g.b.create_block();
        g.b.append_block_params_for_function_params(entry);
        g.b.switch_to_block(entry);
        for (l, t) in f.locals.iter().enumerate() {
            if t.is_counted() && !f.params.contains(&l) {
                let zero = g.b.ins().iconst(g.backend.clif_ty(*t), 0);
                g.b.def_var(g.vars[l], zero);
            }
        }
        for (i, p) in f.params.iter().enumerate() {
            let v = g.b.block_params(entry)[i];
            g.b.def_var(g.vars[*p], v);
        }
        let epilogue = g.b.create_block();
        g.epilogue = Some(epilogue);
        g.stmts(&f.body)?;
        g.b.ins().jump(epilogue, &[]);
        g.b.switch_to_block(epilogue);
        g.stmts(&f.post)?;
        for (l, t) in f.locals.iter().enumerate() {
            if l != f.result && !f.outs.contains(&l) {
                let v = g.b.use_var(g.vars[l]);
                g.release(v, *t);
            }
        }
        let mut results = vec![g.b.use_var(g.vars[f.result])];
        for o in &f.outs {
            results.push(g.b.use_var(g.vars[*o]));
        }
        g.b.ins().return_(&results);
        g.b.seal_all_blocks();
        let config = g.backend.module.target_config();
        g.b.finalize(config);
        Ok(())
    }

    /// `writ_entry(n)` runs entry point n.
    fn entry(
        &mut self,
        ctx: &mut Context,
        fcx: &mut FunctionBuilderContext,
        entries: &[usize],
    ) -> Result<(), String> {
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        let id = self
            .module
            .declare_function("writ_entry", Linkage::Export, &sig)
            .map_err(|e| e.to_string())?;
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::user(1, 0);
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, fcx);
            let start = b.create_block();
            b.append_block_params_for_function_params(start);
            b.switch_to_block(start);
            let n = b.block_params(start)[0];
            for (k, f) in entries.iter().enumerate() {
                let run = b.create_block();
                let next = b.create_block();
                let is = b.ins().icmp_imm_s(IntCC::Equal, n, k as i64);
                b.ins().brif(is, run, &[], next, &[]);
                b.switch_to_block(run);
                let callee = self.module.declare_func_in_func(self.funcs[*f], b.func);
                b.ins().call(callee, &[]);
                b.ins().return_(&[]);
                b.switch_to_block(next);
            }
            b.ins().return_(&[]);
            b.seal_all_blocks();
            b.finalize(self.module.target_config());
        }
        self.module
            .define_function(id, ctx)
            .map_err(|e| format!("Cranelift rejected the entry point: {e:?}"))?;
        self.module.clear_context(ctx);
        Ok(())
    }
}

/// The state of one function being generated.
struct Gen<'b, 'p, 'f> {
    backend: &'b mut Backend<'p>,
    b: FunctionBuilder<'f>,
    vars: Vec<Variable>,
    var_tys: Vec<Ty>,
    /// (continue target, break target) of each enclosing loop.
    loops: Vec<(Block, Block)>,
    epilogue: Option<Block>,
    result: usize,
    refs: HashMap<FuncId, FuncRef>,
    /// Locals read once, moved out of rather than copied (`ir::movable`).
    movable: Vec<bool>,
    /// Locals never read, released as soon as they are set (`ir::unread`).
    unread: Vec<bool>,
}

impl Gen<'_, '_, '_> {
    fn func_ref(&mut self, id: FuncId) -> FuncRef {
        if let Some(r) = self.refs.get(&id) {
            return *r;
        }
        let r = self.backend.module.declare_func_in_func(id, self.b.func);
        self.refs.insert(id, r);
        r
    }

    /// Calls a runtime function; its first result, if any.
    fn call(&mut self, name: &str, args: &[Value]) -> Option<Value> {
        let id = self.backend.runtime.funcs[name];
        let r = self.func_ref(id);
        let call = self.b.ins().call(r, args);
        self.b.inst_results(call).first().copied()
    }

    /// Calls a runtime function that returns a value.
    fn call1(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        self.call(name, args)
            .ok_or_else(|| format!("`{name}` returns nothing"))
    }

    fn data_addr(&mut self, id: DataId) -> Value {
        let gv = self.backend.module.declare_data_in_func(id, self.b.func);
        self.b.ins().symbol_value(self.backend.ptr, gv)
    }

    /// After a jump: later code is unreachable but still needs a block.
    fn dead(&mut self) {
        let block = self.b.create_block();
        self.b.switch_to_block(block);
    }

    fn operand(&mut self, o: &Operand) -> Result<Value, String> {
        Ok(match o {
            Operand::Local(l) => self.b.use_var(self.vars[*l]),
            Operand::Int(n) => self.int_const(*n)?,
            Operand::Float(x) => self.b.ins().f64const(*x),
            Operand::Bool(v) => self.b.ins().iconst(types::I8, i64::from(*v)),
            Operand::Unit => self.b.ins().iconst(types::I8, 0),
            Operand::Str(s) => {
                let id = self.backend.string(s)?;
                self.data_addr(id)
            }
            Operand::Null => self.b.ins().iconst(self.backend.ptr, 0),
        })
    }

    /// An integer constant as a word.
    fn int_const(&mut self, n: i128) -> Result<Value, String> {
        if (-(1i128 << 62)..(1i128 << 62)).contains(&n) {
            return Ok(self.b.ins().iconst(types::I64, (n as i64) << 1));
        }
        let id = self.backend.big(n)?;
        let addr = self.data_addr(id);
        Ok(self.b.ins().iadd_imm_s(addr, 1))
    }

    /// An operand as an owned value: a counted local is retained (copied),
    /// or moved out of when this is its only read.
    fn owned(&mut self, o: &Operand) -> Result<Value, String> {
        let v = self.operand(o)?;
        if let Operand::Local(l) = o {
            let ty = self.var_tys[*l];
            if self.movable[*l] && ty.is_counted() {
                let zero = self.b.ins().iconst(self.backend.clif_ty(ty), 0);
                self.b.def_var(self.vars[*l], zero);
            } else {
                self.retain(v, ty);
            }
        }
        Ok(v)
    }

    /// Releases the locals among `operands` that this statement read for the
    /// last time (`movable`), so a value they shared is unique again sooner:
    /// `m.get(k)` then `m = m.insert(..)` updates `m` in place.
    fn drop_last_reads(&mut self, operands: &[&Operand]) {
        for o in operands {
            if let Operand::Local(l) = o
                && self.movable[*l]
                && self.var_tys[*l].is_counted()
            {
                let ty = self.var_tys[*l];
                let v = self.b.use_var(self.vars[*l]);
                self.release(v, ty);
                let zero = self.b.ins().iconst(self.backend.clif_ty(ty), 0);
                self.b.def_var(self.vars[*l], zero);
            }
        }
    }

    fn retain(&mut self, v: Value, ty: Ty) {
        match ty {
            Ty::Int => self.if_big(v, "writ_int_retain"),
            t if t.is_heap() => self.count(v, true),
            _ => {}
        }
    }

    fn release(&mut self, v: Value, ty: Ty) {
        match ty {
            Ty::Int => self.if_big(v, "writ_int_release"),
            t if t.is_heap() => self.count(v, false),
            _ => {}
        }
    }

    /// Reference counting inline (the count is an object's first word):
    /// null and static objects (count 0) are skipped, and only the last
    /// release calls the runtime, which frees. Most calls were no-ops.
    fn count(&mut self, v: Value, retain: bool) {
        let flags = MemFlagsData::trusted();
        let (check, change, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.ins().brif(v, check, &[], done, &[]);
        self.b.switch_to_block(check);
        let rc = self.b.ins().load(types::I64, flags, v, 0);
        let threshold = if retain { 0 } else { 1 };
        let counted = self
            .b
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThan, rc, threshold);
        let last = self.b.create_block();
        self.b
            .ins()
            .brif(counted, change, &[], if retain { done } else { last }, &[]);
        self.b.switch_to_block(change);
        let step = if retain { 1 } else { -1 };
        let next = self.b.ins().iadd_imm_s(rc, step);
        self.b.ins().store(flags, next, v, 0);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(last);
        if !retain {
            let (free, _) = (self.b.create_block(), ());
            self.b.set_cold_block(free);
            let one = self.b.ins().icmp_imm_s(IntCC::Equal, rc, 1);
            self.b.ins().brif(one, free, &[], done, &[]);
            self.b.switch_to_block(free);
            self.call("writ_release", &[v]);
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// Calls the runtime's `name` on an `Int` word when it is a big integer.
    fn if_big(&mut self, v: Value, name: &str) {
        let (slow, done) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(slow);
        let big = self.b.ins().band_imm_u(v, 1);
        self.b.ins().brif(big, slow, &[], done, &[]);
        self.b.switch_to_block(slow);
        self.call(name, &[v]);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// Whether `o` is a nullable option (D197).
    fn nullable_operand(&self, o: &Operand) -> bool {
        matches!(self.operand_ty(o), Ty::Obj(t) if t != usize::MAX && nullable(&self.backend.program.types, t))
    }

    fn operand_ty(&self, o: &Operand) -> Ty {
        match o {
            Operand::Local(l) => self.var_tys[*l],
            Operand::Int(_) => Ty::Int,
            Operand::Float(_) => Ty::Float,
            Operand::Bool(_) => Ty::Bool,
            Operand::Unit => Ty::Unit,
            Operand::Str(_) => Ty::Str,
            Operand::Null => Ty::Obj(usize::MAX),
        }
    }

    /// A value as a 64-bit slot.
    fn slot_of(&mut self, v: Value, ty: Ty) -> Value {
        match ty {
            Ty::Float => self.b.ins().bitcast(types::I64, MemFlagsData::new(), v),
            Ty::Bool | Ty::Unit => self.b.ins().uextend(types::I64, v),
            _ => v,
        }
    }

    /// A 64-bit slot as a value of `ty`.
    fn value_of_slot(&mut self, v: Value, ty: Ty) -> Value {
        match ty {
            Ty::Float => self.b.ins().bitcast(types::F64, MemFlagsData::new(), v),
            Ty::Bool | Ty::Unit => self.b.ins().ireduce(types::I8, v),
            _ => v,
        }
    }

    /// Assigns `v` to local `l`, releasing its old heap value. A type mismatch
    /// only happens in code after a `return` or `break`, which never runs.
    fn assign(&mut self, l: usize, v: Value) {
        let ty = self.var_tys[l];
        let want = self.backend.clif_ty(ty);
        let v = if self.b.func.dfg.value_type(v) == want {
            v
        } else if want == types::F64 {
            self.b.ins().f64const(0.0)
        } else {
            self.b.ins().iconst(want, 0)
        };
        if ty.is_counted() {
            let old = self.b.use_var(self.vars[l]);
            self.b.def_var(self.vars[l], v);
            self.release(old, ty);
        } else {
            self.b.def_var(self.vars[l], v);
        }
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
                let mut values = vec![self.b.use_var(self.vars[*l])];
                for a in &args[1..] {
                    let ty = self.operand_ty(a);
                    let v = self.operand(a)?;
                    values.push(self.slot_of(v, ty));
                }
                let name = match op {
                    RtOp::ListPush => "writ_list_push_owned",
                    RtOp::ListSet => "writ_list_set_owned",
                    RtOp::ListRemoveLast => "writ_list_remove_last_owned",
                    RtOp::MapInsert => "writ_map_insert_owned",
                    _ => "writ_set_insert_owned",
                };
                let v = self.call1(name, &values)?;
                self.b.def_var(self.vars[*l], v);
                self.drop_last_reads(&args[1..].iter().collect::<Vec<_>>());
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
                let record = self.b.use_var(self.vars[*l]);
                let vty = self.operand_ty(value);
                let v = self.owned(value)?;
                let bits = self.slot_of(v, vty);
                let i = self.b.ins().iconst(types::I64, *index as i64);
                let r = self.call1("writ_update", &[record, i, bits])?;
                self.b.def_var(self.vars[*l], r);
            }
            Stmt::Set(l, rv) => {
                let v = self.rvalue(rv, self.var_tys[*l])?;
                if !matches!(
                    rv,
                    Rvalue::Use(_)
                        | Rvalue::Call { .. }
                        | Rvalue::New { .. }
                        | Rvalue::Closure { .. }
                ) {
                    self.drop_last_reads(&rv.operands());
                }
                self.assign(*l, v);
                if self.unread[*l] && self.var_tys[*l].is_counted() {
                    let ty = self.var_tys[*l];
                    let v = self.b.use_var(self.vars[*l]);
                    self.release(v, ty);
                    let zero = self.b.ins().iconst(self.backend.clif_ty(ty), 0);
                    self.b.def_var(self.vars[*l], zero);
                }
            }
            Stmt::If { cond, then, els } => {
                let c = self.operand(cond)?;
                let (t, e, merge) = (
                    self.b.create_block(),
                    self.b.create_block(),
                    self.b.create_block(),
                );
                self.b.ins().brif(c, t, &[], e, &[]);
                self.b.switch_to_block(t);
                self.stmts(then)?;
                self.b.ins().jump(merge, &[]);
                self.b.switch_to_block(e);
                self.stmts(els)?;
                self.b.ins().jump(merge, &[]);
                self.b.switch_to_block(merge);
            }
            Stmt::Loop { body, step } => {
                let (head, next, exit) = (
                    self.b.create_block(),
                    self.b.create_block(),
                    self.b.create_block(),
                );
                self.b.ins().jump(head, &[]);
                self.b.switch_to_block(head);
                self.loops.push((next, exit));
                self.stmts(body)?;
                self.b.ins().jump(next, &[]);
                self.b.switch_to_block(next);
                self.stmts(step)?;
                self.loops.pop();
                self.b.ins().jump(head, &[]);
                self.b.switch_to_block(exit);
            }
            Stmt::Break | Stmt::Continue => {
                let (next, exit) = *self.loops.last().ok_or("`break` outside a loop")?;
                let target = if matches!(s, Stmt::Break) { exit } else { next };
                self.b.ins().jump(target, &[]);
                self.dead();
            }
            Stmt::Return(o) => {
                let v = self.owned(o)?;
                self.assign(self.result, v);
                let epilogue = self.epilogue.ok_or("no epilogue")?;
                self.b.ins().jump(epilogue, &[]);
                self.dead();
            }
            Stmt::Fail { message, site } => self.fail(message, site)?,
            Stmt::Release(l) => {
                let ty = self.var_tys[*l];
                let v = self.b.use_var(self.vars[*l]);
                self.release(v, ty);
                let zero = self.b.ins().iconst(self.backend.clif_ty(ty), 0);
                self.b.def_var(self.vars[*l], zero);
            }
        }
        Ok(())
    }

    fn fail(&mut self, message: &[Part], site: &Site) -> Result<(), String> {
        for part in message {
            match part {
                Part::Text(t) => self.text(t)?,
                Part::Value(_, Ty::Obj(n))
                    if matches!(self.backend.program.types[*n], ObjType::Cap { .. }) =>
                {
                    let ObjType::Cap { id } = &self.backend.program.types[*n] else {
                        continue;
                    };
                    let shown = format!("<{}>", id.rsplit("::").next().unwrap_or(id));
                    self.text(&shown)?;
                }
                Part::Value(o, ty) => {
                    let v = self.operand(o)?;
                    match ty {
                        Ty::Int => self.call("writ_msg_int", &[v]),
                        Ty::Float => self.call("writ_msg_float", &[v]),
                        Ty::Bool => {
                            let wide = self.b.ins().uextend(types::I64, v);
                            self.call("writ_msg_bool", &[wide])
                        }
                        Ty::Unit => {
                            self.text("Unit")?;
                            None
                        }
                        Ty::Str | Ty::Obj(_) => self.call("writ_msg_obj", &[v]),
                    };
                }
            }
        }
        if site.is_applied() {
            self.call("writ_fail_applied", &[]);
        } else {
            let args = self.site_values(site)?;
            self.call("writ_fail", &args);
        }
        self.b.ins().trap(TrapCode::unwrap_user(1));
        self.dead();
        Ok(())
    }

    /// A site as the runtime takes it: location text and length, module, span.
    fn site_values(&mut self, site: &Site) -> Result<[Value; 5], String> {
        let (ptr, len) = self.str_value(&site.location)?;
        let module = self.b.ins().iconst(types::I64, site.module as i64);
        let lo = self.b.ins().iconst(types::I64, site.span.lo as i64);
        let hi = self.b.ins().iconst(types::I64, site.span.hi as i64);
        Ok([ptr, len, module, lo, hi])
    }

    fn str_value(&mut self, s: &str) -> Result<(Value, Value), String> {
        let data = self.backend.bytes(s.as_bytes())?;
        let ptr = self.data_addr(data);
        let len = self.b.ins().iconst(types::I64, s.len() as i64);
        Ok((ptr, len))
    }

    fn text(&mut self, t: &str) -> Result<(), String> {
        let (ptr, len) = self.str_value(t)?;
        self.call("writ_msg_text", &[ptr, len]);
        Ok(())
    }

    /// Fails at `site` with `message` when `cond` is true.
    fn fail_if(&mut self, cond: Value, message: &str, site: &Site) -> Result<(), String> {
        let (bad, ok) = (self.b.create_block(), self.b.create_block());
        self.b.set_cold_block(bad);
        self.b.ins().brif(cond, bad, &[], ok, &[]);
        self.b.switch_to_block(bad);
        self.fail(&[Part::Text(message.to_string())], site)?;
        self.b.ins().jump(ok, &[]);
        self.b.switch_to_block(ok);
        Ok(())
    }

    /// The value of `rv`, owned, as a value of `want` (the local it goes to).
    fn rvalue(&mut self, rv: &Rvalue, want: Ty) -> Result<Value, String> {
        Ok(match rv {
            Rvalue::Use(o) => self.owned(o)?,
            Rvalue::Not(o) => {
                let v = self.operand(o)?;
                self.b.ins().icmp_imm_s(IntCC::Equal, v, 0)
            }
            Rvalue::Neg { ty, operand, site } => {
                let v = self.operand(operand)?;
                if *ty == Ty::Float {
                    self.b.ins().fneg(v)
                } else {
                    let _ = site;
                    let zero = self.b.ins().iconst(types::I64, 0);
                    self.int_arith(Op::Sub, (zero, Some(0)), (v, None), "writ_int_neg")?
                }
            }
            Rvalue::Binary {
                op,
                ty: Ty::Int,
                lhs,
                rhs,
                site,
            } => {
                let x = (self.operand(lhs)?, small(lhs));
                let y = (self.operand(rhs)?, small(rhs));
                self.int_op(*op, x, y, site)?
            }
            Rvalue::Binary {
                op,
                ty,
                lhs,
                rhs,
                site,
            } => {
                let (x, y) = (self.operand(lhs)?, self.operand(rhs)?);
                self.binary(*op, *ty, x, y, site)?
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
            Rvalue::Field {
                obj,
                ty,
                variant: _,
                index: _,
            } if nullable(&self.backend.program.types, *ty) => {
                let o = self.operand(obj)?;
                self.retain(o, Ty::Obj(*ty));
                o
            }
            Rvalue::Field {
                obj,
                ty,
                variant,
                index,
            } => {
                let o = self.operand(obj)?;
                let offset = HEADER + 8 * *index as i32;
                let bits = self
                    .b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), o, offset);
                let field_ty = self.backend.program.types[*ty]
                    .field(*variant, *index)
                    .ok_or("a field of something other than a record")?;
                self.retain(bits, field_ty);
                self.value_of_slot(bits, field_ty)
            }
            Rvalue::Tag(o) if self.nullable_operand(o) => {
                let o = self.operand(o)?;
                let none = self.b.ins().icmp_imm_s(IntCC::Equal, o, 0);
                let none = self.b.ins().uextend(types::I64, none);
                self.b.ins().ishl_imm_u(none, 1)
            }
            Rvalue::Tag(o) => {
                let o = self.operand(o)?;
                let ptr = self.backend.ptr;
                let desc = self.b.ins().load(ptr, MemFlagsData::trusted(), o, 8);
                let tag = self
                    .b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), desc, 8);
                self.b.ins().ishl_imm_u(tag, 1)
            }
            Rvalue::TypeId(o) => {
                let o = self.operand(o)?;
                let ptr = self.backend.ptr;
                let desc = self.b.ins().load(ptr, MemFlagsData::trusted(), o, 8);
                let ty = self
                    .b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), desc, 64);
                self.b.ins().ishl_imm_u(ty, 1)
            }
            Rvalue::Runtime { op, args } => self.runtime(*op, args, want)?,
            Rvalue::Take { obj, index, .. } => {
                let record = self.operand(obj)?;
                let i = self.b.ins().iconst(types::I64, *index as i64);
                self.call1("writ_take", &[record, i])?
            }
            Rvalue::Update {
                obj, index, value, ..
            } => {
                let record = self.owned(obj)?;
                let vty = self.operand_ty(value);
                let v = self.owned(value)?;
                let bits = self.slot_of(v, vty);
                let i = self.b.ins().iconst(types::I64, *index as i64);
                self.call1("writ_update", &[record, i, bits])?
            }
            Rvalue::Closure { ty, func, captures } => {
                let desc_id = self.backend.desc(*ty, 0)?;
                let desc = self.data_addr(desc_id);
                let n = self.b.ins().iconst(types::I64, 1 + captures.len() as i64);
                let o = self.call1("writ_alloc", &[desc, n])?;
                let callee = self.func_ref(self.backend.funcs[*func]);
                let code = self.b.ins().func_addr(self.backend.ptr, callee);
                let flags = MemFlagsData::trusted();
                self.b.ins().store(flags, code, o, HEADER);
                for (i, c) in captures.iter().enumerate() {
                    let cty = self.operand_ty(c);
                    let v = self.owned(c)?;
                    let bits = self.slot_of(v, cty);
                    self.b
                        .ins()
                        .store(flags, bits, o, HEADER + 8 * (i as i32 + 1));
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
    ) -> Result<Value, String> {
        let ObjType::Fn { params, ret } = &self.backend.program.types[fn_ty] else {
            return Err("a call of something other than a function".into());
        };
        let mut sig = self.backend.module.make_signature();
        sig.params.push(AbiParam::new(self.backend.ptr));
        for p in params {
            sig.params.push(AbiParam::new(self.backend.clif_ty(*p)));
        }
        sig.returns.push(AbiParam::new(self.backend.clif_ty(*ret)));
        let mut values = vec![self.owned(closure)?];
        for a in args {
            values.push(self.owned(a)?);
        }
        let code = self
            .b
            .ins()
            .load(self.backend.ptr, MemFlagsData::trusted(), values[0], HEADER);
        let sig_ref = self.b.import_signature(sig);
        // The callee may blame its preconditions on this call (`Site::applied`).
        let at = self.site_values(site)?;
        self.call("writ_apply_enter", &at);
        let r = self.nested_call(site, |g| {
            let call = g.b.ins().call_indirect(sig_ref, code, &values);
            g.b.inst_results(call)[0]
        })?;
        self.call("writ_apply_leave", &[]);
        Ok(r)
    }

    fn binary(&mut self, op: Op, ty: Ty, x: Value, y: Value, site: &Site) -> Result<Value, String> {
        Ok(match ty {
            Ty::Int => self.int_op(op, (x, None), (y, None), site)?,
            Ty::Float => self.float_op(op, x, y)?,
            Ty::Bool | Ty::Unit => {
                let cc = if op == Op::Eq {
                    IntCC::Equal
                } else {
                    IntCC::NotEqual
                };
                self.b.ins().icmp(cc, x, y)
            }
            Ty::Str if op == Op::Add => self.call1("writ_str_concat", &[x, y])?,
            Ty::Str => {
                let c = self.call1("writ_str_cmp", &[x, y])?;
                let zero = self.b.ins().iconst(types::I64, 0);
                self.b.ins().icmp(int_cc(op), c, zero)
            }
            Ty::Obj(_) => {
                let same = self.call1("writ_eq", &[x, y])?;
                let cc = if op == Op::Eq {
                    IntCC::NotEqual
                } else {
                    IntCC::Equal
                };
                self.b.ins().icmp_imm_s(cc, same, 0)
            }
        })
    }

    fn user_call(
        &mut self,
        func: usize,
        args: &[Operand],
        site: &Site,
        back: &[usize],
    ) -> Result<Value, String> {
        let mut values = Vec::new();
        for a in args {
            values.push(self.owned(a)?);
        }
        let callee = self.func_ref(self.backend.funcs[func]);
        let mut outs = Vec::new();
        let r = self.nested_call(site, |g| {
            let call = g.b.ins().call(callee, &values);
            outs = g.b.inst_results(call)[1..].to_vec();
            g.b.inst_results(call)[0]
        })?;
        for (l, v) in back.iter().zip(outs) {
            self.assign(*l, v);
        }
        Ok(r)
    }

    /// Makes a call one level deeper, failing at `site` past `MAX_DEPTH`.
    fn nested_call(
        &mut self,
        site: &Site,
        call: impl FnOnce(&mut Self) -> Value,
    ) -> Result<Value, String> {
        let depth = self.backend.runtime.depth;
        let addr = self.data_addr(depth);
        let flags = MemFlagsData::trusted();
        let before = self.b.ins().load(types::I64, flags, addr, 0);
        let deeper = self.b.ins().iadd_imm_s(before, 1);
        let too_deep = self
            .b
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThan, deeper, MAX_DEPTH);
        self.fail_if(too_deep, "recursion too deep", site)?;
        self.b.ins().store(flags, deeper, addr, 0);
        let r = call(self);
        self.b.ins().store(flags, before, addr, 0);
        Ok(r)
    }

    fn new_obj(&mut self, ty: usize, variant: usize, fields: &[Operand]) -> Result<Value, String> {
        if nullable(&self.backend.program.types, ty) {
            return match fields.first() {
                Some(f) => self.owned(f),
                None => Ok(self.b.ins().iconst(self.backend.ptr, 0)),
            };
        }
        if fields.is_empty() {
            let id = self.backend.unit(ty, variant)?;
            return Ok(self.data_addr(id));
        }
        let desc_id = self.backend.desc(ty, variant)?;
        let desc = self.data_addr(desc_id);
        let n = self.b.ins().iconst(types::I64, fields.len() as i64);
        let o = self.call1("writ_alloc", &[desc, n])?;
        for (i, f) in fields.iter().enumerate() {
            let fty = self.operand_ty(f);
            let v = self.owned(f)?;
            let bits = self.slot_of(v, fty);
            let offset = HEADER + 8 * i as i32;
            self.b.ins().store(MemFlagsData::trusted(), bits, o, offset);
        }
        Ok(o)
    }

    fn runtime(&mut self, op: RtOp, args: &[Operand], want: Ty) -> Result<Value, String> {
        let mut values = Vec::new();
        for a in args {
            values.push(self.operand(a)?);
        }
        // A capability is the first argument of its methods; most ignore it.
        let rest: Vec<Value> = values.get(1..).unwrap_or(&[]).to_vec();
        let unit = |g: &mut Self| g.b.ins().iconst(types::I8, 0);
        Ok(match op {
            RtOp::Native { name, list } => {
                let mut args = values.clone();
                if let Some(list) = list {
                    let id = self.backend.desc(list, 0)?;
                    args.push(self.data_addr(id));
                }
                if want == Ty::Unit {
                    self.call(name, &args);
                    return Ok(unit(self));
                }
                let r = self.call1(name, &args)?;
                if want == Ty::Bool {
                    self.b.ins().icmp_imm_s(IntCC::NotEqual, r, 0)
                } else {
                    r
                }
            }
            RtOp::StrLen => {
                let n = self.call1("writ_str_len", &values)?;
                self.b.ins().ishl_imm_u(n, 1)
            }
            RtOp::StrToFloat(res) => {
                let ok = self.backend.desc(res, 0)?;
                let err = self.backend.desc(res, 1)?;
                let (ok, err) = (self.data_addr(ok), self.data_addr(err));
                self.call1("writ_str_to_float", &[values[0], ok, err])?
            }
            RtOp::StrCodes(list) => {
                let desc_id = self.backend.desc(list, 0)?;
                let desc = self.data_addr(desc_id);
                self.call1("writ_str_codes", &[values[0], desc])?
            }
            RtOp::StrFromCodes(opt) => {
                let (some, none) = self.option_parts(opt)?;
                self.call1("writ_str_from_codes", &[values[0], some, none])?
            }
            RtOp::StrChars(list) => {
                let desc_id = self.backend.desc(list, 0)?;
                let desc = self.data_addr(desc_id);
                self.call1("writ_str_chars", &[values[0], desc])?
            }
            RtOp::StrToInt(res) => {
                let ok = self.backend.desc(res, 0)?;
                let err = self.backend.desc(res, 1)?;
                let (ok, err) = (self.data_addr(ok), self.data_addr(err));
                self.call1("writ_str_to_int", &[values[0], ok, err])?
            }
            RtOp::Display(ty) => {
                let k = self.b.ins().iconst(
                    types::I64,
                    i64::from(kind_in(&self.backend.program.types, ty)),
                );
                let bits = self.slot_of(values[0], ty);
                self.call1("writ_display", &[k, bits])?
            }
            RtOp::Compare(ty) => {
                let k = self.b.ins().iconst(
                    types::I64,
                    i64::from(kind_in(&self.backend.program.types, ty)),
                );
                let a = self.slot_of(values[0], ty);
                let b = self.slot_of(values[1], ty);
                let c = self.call1("writ_compare", &[k, a, b])?;
                self.b.ins().ishl_imm_u(c, 1)
            }
            RtOp::ListLen => {
                let n = self.call1("writ_list_len", &values)?;
                self.b.ins().ishl_imm_u(n, 1)
            }
            RtOp::ListAt => {
                // The index was checked to be in range, so it is a small Int.
                let index = self.b.ins().sshr_imm_u(values[1], 1);
                let bits = self.call1("writ_list_at", &[values[0], index])?;
                self.value_of_slot(bits, want)
            }
            RtOp::ListPush => {
                let item_ty = self.operand_ty(&args[1]);
                let bits = self.slot_of(values[1], item_ty);
                self.call1("writ_list_push", &[values[0], bits])?
            }
            RtOp::ListSet => {
                let item = self.slot_of(values[2], self.operand_ty(&args[2]));
                self.call1("writ_list_set", &[values[0], values[1], item])?
            }
            RtOp::ListRemoveLast => self.call1("writ_list_remove_last", &values)?,
            RtOp::ListNew(ty) => {
                let desc_id = self.backend.desc(ty, 0)?;
                let desc = self.data_addr(desc_id);
                let cap = self.b.ins().iconst(types::I64, 4);
                self.call1("writ_list_new", &[desc, cap])?
            }
            RtOp::MapNew(ty) => {
                let desc_id = self.backend.desc(ty, 0)?;
                let desc = self.data_addr(desc_id);
                self.call1("writ_map_new", &[desc])?
            }
            RtOp::MapGet(opt) => {
                let key_ty = self.operand_ty(&args[1]);
                let key = self.slot_of(values[1], key_ty);
                let (some, none) = self.option_parts(opt)?;
                self.call1("writ_map_get", &[values[0], key, some, none])?
            }
            RtOp::MapInsert | RtOp::MapRemove | RtOp::MapContains | RtOp::SetInsert => {
                let mut all = vec![values[0]];
                for (a, v) in args[1..].iter().zip(&values[1..]) {
                    all.push(self.slot_of(*v, self.operand_ty(a)));
                }
                let name = match op {
                    RtOp::MapInsert => "writ_map_insert",
                    RtOp::MapRemove => "writ_map_remove",
                    RtOp::MapContains => "writ_map_contains",
                    _ => "writ_set_insert",
                };
                let r = self.call1(name, &all)?;
                if op == RtOp::MapContains {
                    self.b.ins().icmp_imm_s(IntCC::NotEqual, r, 0)
                } else {
                    r
                }
            }
            RtOp::MapLen => {
                let n = self.call1("writ_map_len", &values)?;
                self.b.ins().ishl_imm_u(n, 1)
            }
            RtOp::MapColumn(which, list) => {
                let desc_id = self.backend.desc(list, 0)?;
                let desc = self.data_addr(desc_id);
                let w = self.b.ins().iconst(types::I64, which);
                self.call1("writ_map_column", &[values[0], w, desc])?
            }
            RtOp::SetOf(ty) => {
                let desc_id = self.backend.desc(ty, 0)?;
                let desc = self.data_addr(desc_id);
                self.call1("writ_set_of", &[desc, values[0]])?
            }
            RtOp::SetCombine(which) => {
                let w = self.b.ins().iconst(types::I64, which);
                self.call1("writ_set_combine", &[values[0], values[1], w])?
            }
            RtOp::SetIsSubset => {
                let r = self.call1("writ_set_is_subset", &values)?;
                self.b.ins().icmp_imm_s(IntCC::NotEqual, r, 0)
            }
            RtOp::DataDescribe => self.call1("writ_data_describe", &values)?,
            RtOp::IntToFloat => self.call1("writ_int_to_float", &values)?,
            RtOp::FloatMath(name) => self.call1(name, &values)?,
            RtOp::FloatBits(code) => {
                let c = self.b.ins().iconst(types::I64, code);
                if code % 2 == 0 {
                    self.call1("writ_float_to_bits", &[values[0], c])?
                } else {
                    self.call1("writ_float_from_bits", &[values[0], c])?
                }
            }
            RtOp::Bits(code) => {
                let c = self.b.ins().iconst(types::I64, code);
                self.call1("writ_bits", &[c, values[0], values[1]])?
            }
            RtOp::FloatToInt(res) => {
                let ok = self.backend.desc(res, 0)?;
                let err = self.backend.desc(res, 1)?;
                let (ok, err) = (self.data_addr(ok), self.data_addr(err));
                self.call1("writ_float_to_int", &[values[0], ok, err])?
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
                self.b.ins().ishl_imm_u(n, 1)
            }
            RtOp::BytesToList(list) => {
                let desc_id = self.backend.desc(list, 0)?;
                let desc = self.data_addr(desc_id);
                self.call1("writ_bytes_to_list", &[values[0], desc])?
            }
            RtOp::BytesToText(res) => {
                let Some(Ty::Obj(why)) = self.backend.program.types[res].field(1, 0) else {
                    return Err("`to_text` without `Bytes.NotUtf8`".into());
                };
                let (ok, err, why) = (
                    self.backend.desc(res, 0)?,
                    self.backend.desc(res, 1)?,
                    self.backend.desc(why, 0)?,
                );
                let (ok, err, why) = (self.data_addr(ok), self.data_addr(err), self.data_addr(why));
                self.call1("writ_bytes_to_text", &[values[0], ok, err, why])?
            }
            RtOp::Hash(ty) => {
                let k = self.b.ins().iconst(
                    types::I64,
                    i64::from(kind_in(&self.backend.program.types, ty)),
                );
                let bits = self.slot_of(values[0], ty);
                let h = self.call1("writ_hash", &[k, bits])?;
                self.b.ins().ishl_imm_u(h, 1)
            }
            RtOp::FsRead(res)
            | RtOp::FsReadBytes(res)
            | RtOp::FsWrite(res)
            | RtOp::FsList(res)
            | RtOp::FsRemove(res) => {
                let table_id = self.backend.fs_table(res)?;
                let table = self.data_addr(table_id);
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
                let table_id = self.backend.net_table(res)?;
                let table = self.data_addr(table_id);
                let null = self.b.ins().iconst(self.backend.ptr, 0);
                let (body, timeout) = if post {
                    (values[2], values[3])
                } else {
                    (null, values[2])
                };
                self.call1("writ_net_request", &[values[1], body, timeout, table])?
            }
            RtOp::DbLoad(t) | RtOp::DbAll(t) => {
                let desc_id = self.backend.desc(t, 0)?;
                let desc = self.data_addr(desc_id);
                if matches!(op, RtOp::DbLoad(_)) {
                    self.call1("writ_db_load", &[values[1], values[2], desc])?
                } else {
                    let Some(Ty::Obj(list)) = self.backend.program.types[t].field(0, 1) else {
                        return Err("`all` without a list".into());
                    };
                    let list_id = self.backend.desc(list, 0)?;
                    let list_desc = self.data_addr(list_id);
                    self.call1("writ_db_all", &[values[1], desc, list_desc])?
                }
            }
            RtOp::DbStore => self.call1("writ_db_store", &rest)?,
            RtOp::DbErase => self.call1("writ_db_erase", &rest)?,
            RtOp::SqlConnect => self.call1("writ_sql_connect", &rest)?,
            RtOp::SqlRun { raw, read_only } => {
                let mut all = values[..3].to_vec();
                all.push(if read_only {
                    self.b.ins().iconst(types::I64, 2)
                } else {
                    values[3]
                });
                all.push(self.b.ins().iconst(types::I64, i64::from(read_only)));
                for t in sql_types(&self.backend.program.types, raw)? {
                    let desc_id = self.backend.desc(t, 0)?;
                    all.push(self.data_addr(desc_id));
                }
                for (t, variant) in sql_row_descs(&self.backend.program.types, raw)? {
                    let desc_id = self.backend.desc(t, variant)?;
                    all.push(self.data_addr(desc_id));
                }
                self.call1("writ_sql_run", &all)?
            }
            RtOp::ProcessSpawn(raw) => {
                let desc_id = self.backend.desc(raw, 0)?;
                let desc = self.data_addr(desc_id);
                let mut all = values.clone();
                all.push(desc);
                self.call1("writ_process_spawn", &all)?
            }
            RtOp::ProcessStub => {
                self.call("writ_process_stub", &rest);
                unit(self)
            }
            RtOp::NetSocket { func, raw } => match raw {
                Some(raw) => {
                    let desc_id = self.backend.desc(raw, 0)?;
                    let mut all = rest.clone();
                    all.push(self.data_addr(desc_id));
                    self.call1(func, &all)?
                }
                None => {
                    self.call(func, &rest);
                    unit(self)
                }
            },
            RtOp::ListenAccept(res) => {
                let (opt, incoming) = listen_types(&self.backend.program.types, res)?;
                let (ok, err) = (self.backend.desc(res, 0)?, self.backend.desc(res, 1)?);
                let (some, none) = self.option_parts(opt)?;
                let inc = self.backend.desc(incoming, 0)?;
                let (ok, err, inc) = (self.data_addr(ok), self.data_addr(err), self.data_addr(inc));
                self.call1("writ_listen_accept", &[rest[0], ok, err, some, none, inc])?
            }
            RtOp::ListenReply | RtOp::ListenInject => {
                let name = if op == RtOp::ListenReply {
                    "writ_listen_reply"
                } else {
                    "writ_listen_inject"
                };
                self.call(name, &rest);
                unit(self)
            }
            RtOp::ListenReplies(list) => {
                let desc_id = self.backend.desc(list, 0)?;
                let desc = self.data_addr(desc_id);
                self.call1("writ_listen_replies", &[desc])?
            }
            RtOp::NetStub => {
                self.call("writ_net_stub", &rest);
                unit(self)
            }
            RtOp::FsInside => {
                let inside = self.call1("writ_fs_inside", &values)?;
                self.b.ins().icmp_imm_s(IntCC::NotEqual, inside, 0)
            }
            RtOp::FsWithin => self.call1("writ_fs_within", &values)?,
            RtOp::ConsolePrint | RtOp::ConsoleWrite | RtOp::ConsoleError => {
                let name = match op {
                    RtOp::ConsolePrint => "writ_console_print",
                    RtOp::ConsoleWrite => "writ_console_write",
                    _ => "writ_console_error",
                };
                self.call(name, &rest);
                unit(self)
            }
            RtOp::ConsoleFeed | RtOp::EnvSet | RtOp::EnvSetArgs => {
                let name = match op {
                    RtOp::ConsoleFeed => "writ_console_feed",
                    RtOp::EnvSet => "writ_env_set",
                    _ => "writ_env_set_args",
                };
                self.call(name, &rest);
                unit(self)
            }
            RtOp::ConsoleOutput => self.call1("writ_console_output", &[])?,
            RtOp::LogEmit => {
                self.call("writ_log_emit", &rest);
                unit(self)
            }
            RtOp::LogEntries(list) => {
                let desc_id = self.backend.desc(list, 0)?;
                let desc = self.data_addr(desc_id);
                self.call1("writ_log_entries", &[desc])?
            }
            RtOp::ConsoleErrors => self.call1("writ_console_errors", &[])?,
            RtOp::ConsoleReadLine(opt) => {
                let (some, none) = self.option_parts(opt)?;
                self.call1("writ_console_read_line", &[some, none])?
            }
            RtOp::EnvArgs(list) => {
                let desc_id = self.backend.desc(list, 0)?;
                let desc = self.data_addr(desc_id);
                self.call1("writ_env_args", &[desc])?
            }
            RtOp::EnvGet(opt) => {
                let (some, none) = self.option_parts(opt)?;
                self.call1("writ_env_get", &[values[0], values[1], some, none])?
            }
            RtOp::EnvOnly => self.call1("writ_env_only", &values)?,
            RtOp::EnvVars(map) => {
                let desc_id = self.backend.desc(map, 0)?;
                let desc = self.data_addr(desc_id);
                self.call1("writ_env_vars", &[values[0], desc])?
            }
            RtOp::ClockNow => {
                let ms = self.call1("writ_clock_now", &[])?;
                self.b.ins().ishl_imm_u(ms, 1)
            }
            RtOp::ClockSleep => {
                self.call("writ_clock_sleep", &rest);
                unit(self)
            }
            RtOp::RandomInt => self.call1("writ_random_int", &rest)?,
            RtOp::Exit => {
                self.call("writ_exit", &values);
                unit(self)
            }
            RtOp::MainError(ty) => {
                let k = self.b.ins().iconst(
                    types::I64,
                    i64::from(kind_in(&self.backend.program.types, ty)),
                );
                let bits = self.slot_of(values[0], ty);
                self.call("writ_main_error", &[k, bits]);
                unit(self)
            }
        })
    }

    /// The `Some` descriptor and the static `None` of an `Option` type.
    /// The `Some` descriptor and static `None` the runtime builds an option with; both null for a
    /// nullable option, which the runtime then returns as the payload or null (D197).
    fn option_parts(&mut self, opt: usize) -> Result<(Value, Value), String> {
        if nullable(&self.backend.program.types, opt) {
            let null = self.b.ins().iconst(self.backend.ptr, 0);
            return Ok((null, null));
        }
        let some = self.backend.desc(opt, 0)?;
        let none = self.backend.unit(opt, 1)?;
        Ok((self.data_addr(some), self.data_addr(none)))
    }

    fn int_op(&mut self, op: Op, x: IntArg, y: IntArg, site: &Site) -> Result<Value, String> {
        match op {
            Op::Add => self.int_arith(op, x, y, "writ_int_add"),
            Op::Sub => self.int_arith(op, x, y, "writ_int_sub"),
            Op::Mul => self.int_arith(op, x, y, "writ_int_mul"),
            Op::Div | Op::Rem => {
                if y.1.is_none_or(|n| n == 0) {
                    let zero = self.b.ins().icmp_imm_s(IntCC::Equal, y.0, 0);
                    self.fail_if(zero, "division by zero", site)?;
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

    /// The low bit of the words that may be big integers: nonzero when the
    /// fast path cannot be taken. A small constant is never big.
    fn big_bit(&mut self, x: IntArg, y: IntArg, both: bool) -> Value {
        let tags = match (x.1, y.1) {
            (Some(_), _) => y.0,
            (_, Some(_)) => x.0,
            _ if both => self.b.ins().band(x.0, y.0),
            _ => self.b.ins().bor(x.0, y.0),
        };
        self.b.ins().band_imm_u(tags, 1)
    }

    /// Integer arithmetic: inline on two small integers when the result fits
    /// a word, otherwise the runtime's `slow` function. The divisor of `Div`
    /// and `Rem` is not zero.
    fn int_arith(&mut self, op: Op, x: IntArg, y: IntArg, slow: &str) -> Result<Value, String> {
        let (fast, slow_block, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.set_cold_block(slow_block);
        let r = self.b.append_block_param(done, types::I64);
        let big = self.big_bit(x, y, false);
        self.b.ins().brif(big, slow_block, &[], fast, &[]);
        self.b.switch_to_block(fast);
        let (x, y) = (x.0, y.0);
        // On words 2n and 2m: 2n + 2m = 2(n + m), (2n >> 1) * 2m = 2nm,
        // 2n / 2m = n / m (then doubled) and 2n % 2m = 2(n % m).
        let (v, overflow) = match op {
            Op::Add => self.b.ins().sadd_overflow(x, y),
            Op::Sub => self.b.ins().ssub_overflow(x, y),
            Op::Mul => {
                let n = self.b.ins().sshr_imm_u(x, 1);
                self.b.ins().smul_overflow(n, y)
            }
            Op::Div => {
                let q = self.b.ins().sdiv(x, y);
                self.b.ins().sadd_overflow(q, q)
            }
            _ => {
                let r = self.b.ins().srem(x, y);
                let no = self.b.ins().iconst(types::I8, 0);
                (r, no)
            }
        };
        self.b
            .ins()
            .brif(overflow, slow_block, &[], done, &[v.into()]);
        self.b.switch_to_block(slow_block);
        let v = if slow == "writ_int_neg" {
            self.call1(slow, &[y])?
        } else {
            self.call1(slow, &[x, y])?
        };
        self.b.ins().jump(done, &[v.into()]);
        self.b.switch_to_block(done);
        Ok(r)
    }

    /// An integer comparison: of the words directly unless both (for an
    /// equality) or either (for an order) are big integers. Values are
    /// normalised, so a big integer never equals a small one.
    fn int_compare(&mut self, op: Op, x: IntArg, y: IntArg) -> Result<Value, String> {
        let equality = matches!(op, Op::Eq | Op::Ne);
        if equality && (x.1.is_some() || y.1.is_some()) {
            return Ok(self.b.ins().icmp(int_cc(op), x.0, y.0));
        }
        let (fast, slow, done) = (
            self.b.create_block(),
            self.b.create_block(),
            self.b.create_block(),
        );
        self.b.set_cold_block(slow);
        let r = self.b.append_block_param(done, types::I8);
        let big = self.big_bit(x, y, equality);
        self.b.ins().brif(big, slow, &[], fast, &[]);
        self.b.switch_to_block(fast);
        let v = self.b.ins().icmp(int_cc(op), x.0, y.0);
        self.b.ins().jump(done, &[v.into()]);
        self.b.switch_to_block(slow);
        let c = self.call1("writ_int_cmp", &[x.0, y.0])?;
        let v = self.b.ins().icmp_imm_s(int_cc(op), c, 0);
        self.b.ins().jump(done, &[v.into()]);
        self.b.switch_to_block(done);
        Ok(r)
    }

    fn float_op(&mut self, op: Op, x: Value, y: Value) -> Result<Value, String> {
        let cc = match op {
            Op::Add => return Ok(self.b.ins().fadd(x, y)),
            Op::Sub => return Ok(self.b.ins().fsub(x, y)),
            Op::Mul => return Ok(self.b.ins().fmul(x, y)),
            Op::Div => return Ok(self.b.ins().fdiv(x, y)),
            Op::Rem => return self.call1("fmod", &[x, y]),
            Op::Eq => FloatCC::Equal,
            Op::Ne => FloatCC::NotEqual,
            Op::Lt => FloatCC::LessThan,
            Op::Le => FloatCC::LessThanOrEqual,
            Op::Gt => FloatCC::GreaterThan,
            Op::Ge => FloatCC::GreaterThanOrEqual,
        };
        Ok(self.b.ins().fcmp(cc, x, y))
    }
}

/// The fields of a runtime descriptor (`runtime.c`): kind number, name,
/// field kinds, NUL-terminated field names, positional flag, field count.
pub(super) struct DescParts {
    pub kind: i64,
    pub name: String,
    pub kinds: Vec<u8>,
    pub names: Vec<u8>,
    pub positional: bool,
    pub nfields: usize,
}

/// The descriptor of `ty`'s variant `variant` (0 for records and lists).
pub(super) fn desc_parts(types: &[ObjType], ty: usize, variant: usize) -> DescParts {
    let (kind, name, kinds, names, positional, nfields) = match &types[ty] {
        ObjType::Data { variants, .. } => {
            let v = &variants[variant];
            let mut names = Vec::new();
            for (n, _) in &v.fields {
                names.extend(n.as_bytes());
                names.push(0);
            }
            let positional = v.fields.len() == 1 && v.fields[0].0 == "0";
            let kinds: Vec<u8> = v.fields.iter().map(|(_, t)| kind_in(types, *t)).collect();
            (0, v.name.clone(), kinds, names, positional, v.fields.len())
        }
        ObjType::List { item } => (
            1,
            "List".to_string(),
            vec![kind_in(types, *item)],
            Vec::new(),
            false,
            0,
        ),
        ObjType::Cap { id } => (0, id.clone(), Vec::new(), Vec::new(), false, 0),
        ObjType::Fn { .. } => (
            4,
            "<function>".to_string(),
            Vec::new(),
            Vec::new(),
            false,
            0,
        ),
        ObjType::Iface { id } => (0, id.clone(), Vec::new(), Vec::new(), false, 0),
        ObjType::Map { key, value } => (
            5,
            "Map".to_string(),
            vec![kind_in(types, *key), kind_in(types, *value)],
            Vec::new(),
            false,
            0,
        ),
        ObjType::Bytes => (7, "Bytes".to_string(), Vec::new(), Vec::new(), false, 0),
        ObjType::Set { item } => (
            6,
            "Set".to_string(),
            vec![kind_in(types, *item), b'u'],
            Vec::new(),
            false,
            0,
        ),
        ObjType::Closure { captures } => {
            let mut kinds = vec![b'u'];
            kinds.extend(captures.iter().map(|t| kind_in(types, *t)));
            let names = vec![0; kinds.len()];
            let n = kinds.len();
            (4, "<function>".to_string(), kinds, names, false, n)
        }
    };
    DescParts {
        kind,
        name,
        kinds,
        names,
        positional,
        nfields,
    }
}

/// The descriptors of the runtime's `fs_types` for the result type `res`:
/// `Ok`, `Err`, the four `Fs.Error` variants, and the list type of `Fs.list`.
pub(super) fn fs_table_descs(
    types: &[ObjType],
    res: usize,
) -> Result<Vec<Option<(usize, usize)>>, String> {
    let field = |t: usize, v: usize| types[t].field(v, 0);
    let Some(Ty::Obj(err)) = field(res, 1) else {
        return Err("an `Fs` result without `Fs.Error`".into());
    };
    let list = match field(res, 0) {
        Some(Ty::Obj(l)) if matches!(types[l], ObjType::List { .. }) => Some((l, 0)),
        _ => None,
    };
    let mut descs = vec![Some((res, 0)), Some((res, 1))];
    descs.extend((0..4).map(|v| Some((err, v))));
    descs.push(list);
    Ok(descs)
}

/// The descriptors of the runtime's `net_types` for the result type `res`:
/// `Ok`, `Err`, `Net.Response`, then the four `Net.Error` variants.
pub(super) fn net_table_descs(
    types: &[ObjType],
    res: usize,
) -> Result<Vec<Option<(usize, usize)>>, String> {
    let field = |t: usize, v: usize| types[t].field(v, 0);
    let (Some(Ty::Obj(resp)), Some(Ty::Obj(err))) = (field(res, 0), field(res, 1)) else {
        return Err("a `Net` result without its types".into());
    };
    let mut descs = vec![Some((res, 0)), Some((res, 1)), Some((resp, 0))];
    descs.extend((0..4).map(|v| Some((err, v))));
    Ok(descs)
}

/// An `Int` word, and its value when it is a constant small enough for one.
type IntArg = (Value, Option<i128>);

pub(super) fn small(o: &Operand) -> Option<i128> {
    match o {
        Operand::Int(n) if (-(1i128 << 62)..(1i128 << 62)).contains(n) => Some(*n),
        _ => None,
    }
}

/// The signed integer condition of a comparison.
fn int_cc(op: Op) -> IntCC {
    match op {
        Op::Eq => IntCC::Equal,
        Op::Ne => IntCC::NotEqual,
        Op::Lt => IntCC::SignedLessThan,
        Op::Le => IntCC::SignedLessThanOrEqual,
        Op::Gt => IntCC::SignedGreaterThan,
        _ => IntCC::SignedGreaterThanOrEqual,
    }
}

/// The `Option<Net.Incoming>` and `Net.Incoming` types inside the result
/// type of `listen.accept`.
/// The types `writ_sql_run` builds: the `Raw` record, then its lists of
/// strings, integers, floats and bytes.
pub(super) fn sql_types(types: &[ObjType], raw: usize) -> Result<[usize; 5], String> {
    let list = |index: usize| match types[raw].field(0, index) {
        Some(Ty::Obj(t)) => Ok(t),
        _ => Err("`Sql` without its `Raw` record".to_string()),
    };
    Ok([raw, list(4)?, list(5)?, list(7)?, list(9)?])
}

/// The descriptors `writ_sql_run` builds rows with, as (type, variant): the
/// `List<Data>` of rows, a row's `List<Data.Entry>`, `Data.Entry`, and the
/// `Data` variants `Null`, `Int`, `Float`, `Text`, `Bytes` and `Table`.
pub(super) fn sql_row_descs(types: &[ObjType], raw: usize) -> Result<Vec<(usize, usize)>, String> {
    let missing = || "`Sql` without its rows".to_string();
    let Some(Ty::Obj(rows)) = types[raw].field(0, 10) else {
        return Err(missing());
    };
    let ObjType::List {
        item: Ty::Obj(data),
    } = types[rows]
    else {
        return Err(missing());
    };
    let ObjType::Data { variants, .. } = &types[data] else {
        return Err(missing());
    };
    let variant = |name: &str| {
        variants
            .iter()
            .position(|v| v.name == name)
            .ok_or_else(missing)
    };
    let table = variant("Table")?;
    let Some(Ty::Obj(entries)) = types[data].field(table, 0) else {
        return Err(missing());
    };
    let ObjType::List {
        item: Ty::Obj(entry),
    } = types[entries]
    else {
        return Err(missing());
    };
    let mut out = vec![(rows, 0), (entries, 0), (entry, 0)];
    for name in ["Null", "Int", "Float", "Text", "Bytes", "Table"] {
        out.push((data, variant(name)?));
    }
    Ok(out)
}

pub(super) fn listen_types(types: &[ObjType], res: usize) -> Result<(usize, usize), String> {
    let Some(Ty::Obj(opt)) = types[res].field(0, 0) else {
        return Err("`accept` without an `Option`".into());
    };
    let Some(Ty::Obj(incoming)) = types[opt].field(0, 0) else {
        return Err("`accept` without `Net.Incoming`".into());
    };
    Ok((opt, incoming))
}
