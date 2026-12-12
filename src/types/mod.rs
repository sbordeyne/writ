//! Type checking (M2): local type inference inside bodies, against mandatory
//! signatures. Checks expressions, record literals and `with`, field access,
//! calls (arity and labels), methods, `?`, contracts, exhaustive `match` and
//! interface implementations, and reports the expected type of every typed
//! hole. Refinements are erased to their base type; M4 and M5 verify them.
//!
//! Only modules that resolved without errors are type checked (D029).

mod caps;
mod check;
pub(crate) mod env;
mod exhaust;
pub(crate) mod ty;

pub use caps::{CapParam, FnCaps};
pub use ty::Ty;

use crate::ast::Module;
use crate::diagnostic::Diagnostic;
use crate::resolve::Resolution;
use crate::span::Span;
use serde::Serialize;
use std::collections::HashMap;

pub struct TypeInput<'a> {
    pub name: &'a str,
    pub ast: &'a Module,
    pub src: &'a str,
    /// `None` for a module with syntax errors: it contributes nothing.
    pub resolution: Option<&'a Resolution>,
    /// False to only use the module's signatures, without checking its bodies.
    pub check: bool,
}

/// A typed hole (`?` or `?name`) and what could fill it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Hole {
    pub span: Span,
    pub name: Option<String>,
    /// The type the hole must have, `_` where it is not known yet.
    pub expected: String,
    /// Local values in scope whose type is exactly the expected type.
    pub candidates: Vec<String>,
}

#[derive(Default)]
pub struct TypeOutput {
    pub diagnostics: Vec<Diagnostic>,
    pub holes: Vec<Hole>,
    /// Capability parameters of each function and method.
    pub caps: Vec<FnCaps>,
    /// The type of every checked expression, by span; for the verifier.
    pub types: HashMap<Span, Ty>,
    /// Method and field names after a `.`, and what each one names (`bank::Ledger::find`).
    pub method_refs: Vec<(Span, crate::resolve::DefId)>,
    /// Expressions of a primitive type accepted as an interface value, by
    /// span: compiled code boxes them there.
    pub coercions: HashMap<Span, Ty>,
}

/// Type checks every module marked `check`; one output per input, in order.
pub fn typecheck(inputs: &[TypeInput]) -> Vec<TypeOutput> {
    let env = env::Env::build(inputs);
    (0..inputs.len())
        .map(|i| {
            if inputs[i].check && inputs[i].resolution.is_some() {
                let mut out = check::check_module(&env, i);
                out.caps = caps::check_module(&env, i, &mut out.diagnostics);
                out.diagnostics.sort_by_key(|d| (d.span.lo, d.code));
                out
            } else {
                TypeOutput::default()
            }
        })
        .collect()
}
