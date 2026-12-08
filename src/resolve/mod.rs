//! Name resolution (M1). Every name in a module is linked to its definition:
//! a module-level item of this or another module, or a local binding. The
//! result is a side table (`Resolution`); the AST is never mutated.
//!
//! Modules that failed to parse are not resolved, and lookups into them that
//! fail stay silent, so a syntax error never causes a cascade of bogus
//! "unknown name" errors.

mod items;
mod scope;
mod walk;

use crate::ast::Module;
use crate::diagnostic::Diagnostic;
use crate::span::Span;
use serde::Serialize;
use std::collections::HashMap;

/// The module every other module implicitly imports.
pub const PRELUDE: &str = "std.prelude";

/// Stable identity of a definition:
/// * `module::Name` for a module-level item;
/// * `module::Owner::name` for a variant, field or method;
/// * `local:<byte offset>` for a local binding;
/// * `builtin::result` and `builtin::old` inside `ensures`;
/// * the module path itself for a module.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct DefId(pub String);

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Def {
    pub id: DefId,
    pub name: String,
    pub kind: &'static str,
    pub public: bool,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Local {
    pub id: DefId,
    pub name: String,
    pub kind: &'static str,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Reference {
    pub span: Span,
    pub name: String,
    pub target: DefId,
}

/// Name resolution of one module, as exposed under `"resolution"` in JSON.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Resolution {
    pub module: String,
    /// Definitions declared at the top level of this module.
    pub defs: Vec<Def>,
    /// Local bindings: parameters, variables, pattern bindings, type parameters.
    pub locals: Vec<Local>,
    /// Every resolved use of a name, in source order.
    pub references: Vec<Reference>,
}

pub struct ModuleInput<'a> {
    pub name: &'a str,
    pub ast: &'a Module,
    pub src: &'a str,
    /// False if the module has syntax errors: it is then not resolved.
    pub parse_ok: bool,
}

pub struct ModuleOutput {
    pub diagnostics: Vec<Diagnostic>,
    pub resolution: Option<Resolution>,
}

/// Resolves every module of a program; one output per input, in order.
pub fn resolve(modules: &[ModuleInput]) -> Vec<ModuleOutput> {
    let mut item_diags: Vec<Vec<Diagnostic>> = Vec::new();
    let mut all: HashMap<String, items::ModuleItems> = HashMap::new();
    for m in modules {
        let mut diags = Vec::new();
        let collected = items::collect(m.name, m.ast, m.parse_ok, &mut diags);
        all.insert(m.name.to_string(), collected);
        item_diags.push(diags);
    }
    modules
        .iter()
        .zip(item_diags)
        .map(|(m, diags)| {
            if !m.parse_ok {
                return ModuleOutput {
                    diagnostics: Vec::new(),
                    resolution: None,
                };
            }
            let me = &all[m.name];
            let (diagnostics, resolution) = walk::resolve_module(m.ast, m.src, me, &all, diags);
            ModuleOutput {
                diagnostics,
                resolution: Some(resolution),
            }
        })
        .collect()
}
