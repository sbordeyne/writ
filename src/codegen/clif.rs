//! Cranelift backend: Writ IR to a native object file for the host. The
//! object calls a small C runtime (`runtime.c`) to build failure messages and
//! stop the program; it exports `writ_entry(n)`, which runs entry point n.

use super::ir::{Func, MAX_DEPTH, Op, Operand, Part, Program, Rvalue, Site, Stmt, Ty};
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

const OVERFLOW: &str = "integer overflow: compiled `Int` is 64 bits for now";

/// The runtime functions the generated code calls.
struct Runtime {
    msg_text: FuncId,
    msg_int: FuncId,
    msg_float: FuncId,
    msg_bool: FuncId,
    fail: FuncId,
    fmod: FuncId,
    depth: DataId,
}

struct Backend {
    module: ObjectModule,
    runtime: Runtime,
    funcs: Vec<FuncId>,
    strings: HashMap<String, DataId>,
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
        funcs: Vec::new(),
        strings: HashMap::new(),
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

fn symbol(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn declare_runtime(module: &mut ObjectModule, ptr: Type) -> Result<Runtime, String> {
    let mut import = |name: &str, params: &[Type], returns: &[Type]| {
        let mut sig = module.make_signature();
        sig.params.extend(params.iter().map(|t| AbiParam::new(*t)));
        sig.returns
            .extend(returns.iter().map(|t| AbiParam::new(*t)));
        module
            .declare_function(name, Linkage::Import, &sig)
            .map_err(|e| e.to_string())
    };
    let i64 = types::I64;
    let f64 = types::F64;
    let runtime = Runtime {
        msg_text: import("writ_msg_text", &[ptr, i64], &[])?,
        msg_int: import("writ_msg_int", &[i64], &[])?,
        msg_float: import("writ_msg_float", &[f64], &[])?,
        // Booleans cross into C as 64-bit words: C callees may not extend bytes.
        msg_bool: import("writ_msg_bool", &[i64], &[])?,
        fail: import("writ_fail", &[ptr, i64, i64, i64, i64], &[])?,
        fmod: import("fmod", &[f64, f64], &[f64])?,
        depth: module
            .declare_data("writ_depth", Linkage::Import, true, false)
            .map_err(|e| e.to_string())?,
    };
    Ok(runtime)
}

fn clif_ty(t: Ty) -> Type {
    match t {
        Ty::Int => types::I64,
        Ty::Float => types::F64,
        Ty::Bool | Ty::Unit => types::I8,
    }
}

impl Backend {
    fn signature(&self, f: &Func) -> Signature {
        let mut sig = self.module.make_signature();
        for p in &f.params {
            sig.params.push(AbiParam::new(clif_ty(f.locals[*p])));
        }
        sig.returns.push(AbiParam::new(clif_ty(f.ret)));
        sig
    }

    fn string(&mut self, s: &str) -> Result<DataId, String> {
        if let Some(id) = self.strings.get(s) {
            return Ok(*id);
        }
        let name = format!("writ_str_{}", self.strings.len());
        let id = self
            .module
            .declare_data(&name, Linkage::Local, false, false)
            .map_err(|e| e.to_string())?;
        let mut data = DataDescription::new();
        data.define(s.as_bytes().to_vec().into_boxed_slice());
        self.module
            .define_data(id, &data)
            .map_err(|e| e.to_string())?;
        self.strings.insert(s.to_string(), id);
        Ok(id)
    }

    fn function(
        &mut self,
        ctx: &mut Context,
        fcx: &mut FunctionBuilderContext,
        f: &Func,
    ) -> Result<(), String> {
        let b = FunctionBuilder::new(&mut ctx.func, fcx);
        let mut g = Gen {
            backend: self,
            b,
            vars: Vec::new(),
            var_tys: f.locals.iter().map(|t| clif_ty(*t)).collect(),
            loops: Vec::new(),
            epilogue: None,
            result: None,
            refs: HashMap::new(),
        };
        g.vars = f
            .locals
            .iter()
            .map(|t| g.b.declare_var(clif_ty(*t)))
            .collect();
        let entry = g.b.create_block();
        g.b.append_block_params_for_function_params(entry);
        g.b.switch_to_block(entry);
        for (i, p) in f.params.iter().enumerate() {
            let v = g.b.block_params(entry)[i];
            g.b.def_var(g.vars[*p], v);
        }
        let epilogue = g.b.create_block();
        g.epilogue = Some(epilogue);
        g.result = Some((g.vars[f.result], clif_ty(f.ret)));
        g.stmts(&f.body)?;
        g.b.ins().jump(epilogue, &[]);
        g.b.switch_to_block(epilogue);
        g.stmts(&f.post)?;
        let r = g.b.use_var(g.vars[f.result]);
        g.b.ins().return_(&[r]);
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
struct Gen<'b, 'f> {
    backend: &'b mut Backend,
    b: FunctionBuilder<'f>,
    vars: Vec<Variable>,
    var_tys: Vec<Type>,
    /// (continue target, break target) of each enclosing loop.
    loops: Vec<(Block, Block)>,
    epilogue: Option<Block>,
    result: Option<(Variable, Type)>,
    refs: HashMap<FuncId, FuncRef>,
}

impl Gen<'_, '_> {
    fn func_ref(&mut self, id: FuncId) -> FuncRef {
        if let Some(r) = self.refs.get(&id) {
            return *r;
        }
        let r = self.backend.module.declare_func_in_func(id, self.b.func);
        self.refs.insert(id, r);
        r
    }

    /// After a jump: later code is unreachable but still needs a block.
    fn dead(&mut self) {
        let block = self.b.create_block();
        self.b.switch_to_block(block);
    }

    fn operand(&mut self, o: Operand) -> Value {
        match o {
            Operand::Local(l) => self.b.use_var(self.vars[l]),
            Operand::Int(n) => self.b.ins().iconst(types::I64, n),
            Operand::Float(x) => self.b.ins().f64const(x),
            Operand::Bool(v) => self.b.ins().iconst(types::I8, i64::from(v)),
            Operand::Unit => self.b.ins().iconst(types::I8, 0),
        }
    }

    /// Assigns `v` to a variable. A type mismatch only happens in code after a
    /// `return` or `break`, which never runs.
    fn assign(&mut self, var: Variable, v: Value, want: Type) {
        let v = if self.b.func.dfg.value_type(v) == want {
            v
        } else if want == types::F64 {
            self.b.ins().f64const(0.0)
        } else {
            self.b.ins().iconst(want, 0)
        };
        self.b.def_var(var, v);
    }

    fn stmts(&mut self, stmts: &[Stmt]) -> Result<(), String> {
        for s in stmts {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), String> {
        match s {
            Stmt::Set(l, rv) => {
                let v = self.rvalue(rv)?;
                self.assign(self.vars[*l], v, self.var_tys[*l]);
            }
            Stmt::If { cond, then, els } => {
                let c = self.operand(*cond);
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
                let v = self.operand(*o);
                let (var, want) = self.result.ok_or("no result variable")?;
                self.assign(var, v, want);
                let epilogue = self.epilogue.ok_or("no epilogue")?;
                self.b.ins().jump(epilogue, &[]);
                self.dead();
            }
            Stmt::Fail { message, site } => self.fail(message, site)?,
        }
        Ok(())
    }

    fn fail(&mut self, message: &[Part], site: &Site) -> Result<(), String> {
        for part in message {
            match part {
                Part::Text(t) => self.text(t)?,
                Part::Value(o, ty) => {
                    let v = self.operand(*o);
                    let rt = &self.backend.runtime;
                    let (f, v) = match ty {
                        Ty::Int => (rt.msg_int, v),
                        Ty::Float => (rt.msg_float, v),
                        Ty::Bool => {
                            let f = rt.msg_bool;
                            (f, self.b.ins().uextend(types::I64, v))
                        }
                        Ty::Unit => {
                            self.text("Unit")?;
                            continue;
                        }
                    };
                    let r = self.func_ref(f);
                    self.b.ins().call(r, &[v]);
                }
            }
        }
        let (ptr, len) = self.str_value(&site.location)?;
        let module = self.b.ins().iconst(types::I64, site.module as i64);
        let lo = self.b.ins().iconst(types::I64, site.span.lo as i64);
        let hi = self.b.ins().iconst(types::I64, site.span.hi as i64);
        let r = self.func_ref(self.backend.runtime.fail);
        self.b.ins().call(r, &[ptr, len, module, lo, hi]);
        self.b.ins().trap(TrapCode::unwrap_user(1));
        self.dead();
        Ok(())
    }

    fn str_value(&mut self, s: &str) -> Result<(Value, Value), String> {
        let data = self.backend.string(s)?;
        let gv = self.backend.module.declare_data_in_func(data, self.b.func);
        let ptr = self.b.ins().symbol_value(self.backend.ptr, gv);
        let len = self.b.ins().iconst(types::I64, s.len() as i64);
        Ok((ptr, len))
    }

    fn text(&mut self, t: &str) -> Result<(), String> {
        let (ptr, len) = self.str_value(t)?;
        let r = self.func_ref(self.backend.runtime.msg_text);
        self.b.ins().call(r, &[ptr, len]);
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

    fn rvalue(&mut self, rv: &Rvalue) -> Result<Value, String> {
        Ok(match rv {
            Rvalue::Use(o) => self.operand(*o),
            Rvalue::Not(o) => {
                let v = self.operand(*o);
                self.b.ins().icmp_imm_s(IntCC::Equal, v, 0)
            }
            Rvalue::Neg { ty, operand, site } => {
                let v = self.operand(*operand);
                if *ty == Ty::Float {
                    self.b.ins().fneg(v)
                } else {
                    let min = self.b.ins().icmp_imm_s(IntCC::Equal, v, i64::MIN);
                    self.fail_if(min, OVERFLOW, site)?;
                    self.b.ins().ineg(v)
                }
            }
            Rvalue::Binary {
                op,
                ty,
                lhs,
                rhs,
                site,
            } => {
                let (x, y) = (self.operand(*lhs), self.operand(*rhs));
                match ty {
                    Ty::Int => self.int_op(*op, x, y, site)?,
                    Ty::Float => self.float_op(*op, x, y),
                    Ty::Bool | Ty::Unit => {
                        let cc = if *op == Op::Eq {
                            IntCC::Equal
                        } else {
                            IntCC::NotEqual
                        };
                        self.b.ins().icmp(cc, x, y)
                    }
                }
            }
            Rvalue::Call { func, args, site } => {
                let args: Vec<Value> = args.iter().map(|a| self.operand(*a)).collect();
                let gv = self
                    .backend
                    .module
                    .declare_data_in_func(self.backend.runtime.depth, self.b.func);
                let addr = self.b.ins().symbol_value(self.backend.ptr, gv);
                let depth = self
                    .b
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), addr, 0);
                let deeper = self.b.ins().iadd_imm_s(depth, 1);
                let too_deep = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThan, deeper, MAX_DEPTH);
                self.fail_if(too_deep, "recursion too deep", site)?;
                self.b.ins().store(MemFlagsData::trusted(), deeper, addr, 0);
                let callee = self.func_ref(self.backend.funcs[*func]);
                let call = self.b.ins().call(callee, &args);
                let r = self.b.inst_results(call)[0];
                self.b.ins().store(MemFlagsData::trusted(), depth, addr, 0);
                r
            }
        })
    }

    fn int_op(&mut self, op: Op, x: Value, y: Value, site: &Site) -> Result<Value, String> {
        let cc = match op {
            Op::Add | Op::Sub | Op::Mul => {
                let (r, overflow) = match op {
                    Op::Add => self.b.ins().sadd_overflow(x, y),
                    Op::Sub => self.b.ins().ssub_overflow(x, y),
                    _ => self.b.ins().smul_overflow(x, y),
                };
                self.fail_if(overflow, OVERFLOW, site)?;
                return Ok(r);
            }
            Op::Div | Op::Rem => {
                let zero = self.b.ins().icmp_imm_s(IntCC::Equal, y, 0);
                self.fail_if(zero, "division by zero", site)?;
                let minus_one = self.b.ins().icmp_imm_s(IntCC::Equal, y, -1);
                if op == Op::Div {
                    let min = self.b.ins().icmp_imm_s(IntCC::Equal, x, i64::MIN);
                    let both = self.b.ins().band(min, minus_one);
                    self.fail_if(both, OVERFLOW, site)?;
                    return Ok(self.b.ins().sdiv(x, y));
                }
                // x % -1 is 0, but the hardware may trap on i64::MIN % -1.
                let one = self.b.ins().iconst(types::I64, 1);
                let y = self.b.ins().select(minus_one, one, y);
                return Ok(self.b.ins().srem(x, y));
            }
            Op::Eq => IntCC::Equal,
            Op::Ne => IntCC::NotEqual,
            Op::Lt => IntCC::SignedLessThan,
            Op::Le => IntCC::SignedLessThanOrEqual,
            Op::Gt => IntCC::SignedGreaterThan,
            Op::Ge => IntCC::SignedGreaterThanOrEqual,
        };
        Ok(self.b.ins().icmp(cc, x, y))
    }

    fn float_op(&mut self, op: Op, x: Value, y: Value) -> Value {
        let cc = match op {
            Op::Add => return self.b.ins().fadd(x, y),
            Op::Sub => return self.b.ins().fsub(x, y),
            Op::Mul => return self.b.ins().fmul(x, y),
            Op::Div => return self.b.ins().fdiv(x, y),
            Op::Rem => {
                let r = self.func_ref(self.backend.runtime.fmod);
                let call = self.b.ins().call(r, &[x, y]);
                return self.b.inst_results(call)[0];
            }
            Op::Eq => FloatCC::Equal,
            Op::Ne => FloatCC::NotEqual,
            Op::Lt => FloatCC::LessThan,
            Op::Le => FloatCC::LessThanOrEqual,
            Op::Gt => FloatCC::GreaterThan,
            Op::Ge => FloatCC::GreaterThanOrEqual,
        };
        self.b.ins().fcmp(cc, x, y)
    }
}
