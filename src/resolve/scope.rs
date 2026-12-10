//! A module's top-level scope: the prelude, then the module's own items, then
//! its `use` imports. Own items and imports override the prelude; an import
//! that conflicts with an own item or with another import is E0203.

use super::PRELUDE;
use super::items::{Item, ModuleItems};
use crate::ast::{Ident, Module, Use};
use crate::diagnostic::{Diagnostic, codes};
use crate::naming::starts_upper;
use crate::span::Span;
use crate::suggest::closest;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Prelude,
    Local,
    /// Index of the `use` declaration in `Module::uses`.
    Import(usize),
}

#[derive(Clone, Copy)]
pub(crate) enum Bound<'a> {
    Item(&'a Item),
    Module(&'a ModuleItems),
    /// A name bound by an import that failed (already reported). Using it
    /// reports nothing more, so one bad import does not cascade.
    Unknown,
}

#[derive(Clone, Copy)]
pub(crate) struct Entry<'a> {
    pub bound: Bound<'a>,
    pub origin: Origin,
}

#[derive(Default)]
pub(crate) struct ModuleScope<'a> {
    pub types: HashMap<String, Entry<'a>>,
    pub values: HashMap<String, Entry<'a>>,
    pub modules: HashMap<String, Entry<'a>>,
    /// Imports already reported as conflicting: never also "unused".
    pub conflicting: Vec<usize>,
}

/// What a `use` path names.
enum UseTarget<'a> {
    Module(&'a ModuleItems),
    Items {
        ty: Option<&'a Item>,
        value: Option<&'a Item>,
    },
    Unknown,
}

pub(crate) fn build<'a>(
    module: &Module,
    me: &'a ModuleItems,
    all: &'a HashMap<String, ModuleItems>,
    diags: &mut Vec<Diagnostic>,
) -> ModuleScope<'a> {
    let mut scope = ModuleScope::default();
    if me.name != PRELUDE
        && let Some(prelude) = all.get(PRELUDE)
    {
        add_items(&mut scope.types, &prelude.types, Origin::Prelude, true);
        add_items(&mut scope.values, &prelude.values, Origin::Prelude, true);
    }
    add_items(&mut scope.types, &me.types, Origin::Local, false);
    add_items(&mut scope.values, &me.values, Origin::Local, false);
    for (index, u) in module.uses.iter().enumerate() {
        let target = resolve_use(u, me, all, diags);
        let name = u
            .alias
            .as_ref()
            .or(u.path.last())
            .expect("a use path is never empty");
        let origin = Origin::Import(index);
        let mut conflict: Option<String> = None;
        let mut bind = |map: &mut HashMap<String, Entry<'a>>, bound: Bound<'a>| {
            let entry = Entry { bound, origin };
            if let Some(message) = insert_import(map, &name.name, entry) {
                conflict.get_or_insert(message);
            }
        };
        match target {
            UseTarget::Module(m) => bind(&mut scope.modules, Bound::Module(m)),
            UseTarget::Items { ty, value } => {
                if let Some(item) = ty {
                    bind(&mut scope.types, Bound::Item(item));
                }
                if let Some(item) = value {
                    bind(&mut scope.values, Bound::Item(item));
                }
            }
            UseTarget::Unknown if starts_upper(&name.name) => {
                bind(&mut scope.types, Bound::Unknown);
                bind(&mut scope.values, Bound::Unknown);
            }
            UseTarget::Unknown => {
                bind(&mut scope.values, Bound::Unknown);
                bind(&mut scope.modules, Bound::Unknown);
            }
        }
        if let Some(message) = conflict {
            let d = Diagnostic::error(codes::IMPORT_CONFLICT, u.span, message)
                .with_help("rename one of them with `use path.Name as OtherName`");
            diags.push(d);
            scope.conflicting.push(index);
        }
    }
    scope
}

fn add_items<'a>(
    map: &mut HashMap<String, Entry<'a>>,
    items: &'a HashMap<String, Item>,
    origin: Origin,
    public_only: bool,
) {
    for (name, item) in items {
        let nested = name.contains('.');
        if !nested && (item.public || !public_only) {
            let bound = Bound::Item(item);
            map.insert(name.clone(), Entry { bound, origin });
        }
    }
}

/// Binds an import, or returns why it conflicts with an existing binding.
fn insert_import<'a>(
    map: &mut HashMap<String, Entry<'a>>,
    name: &str,
    entry: Entry<'a>,
) -> Option<String> {
    let conflict = match map.get(name) {
        Some(existing) if existing.origin == Origin::Local => Some(format!(
            "import of `{name}` conflicts with a declaration of this module"
        )),
        Some(existing) if matches!(existing.origin, Origin::Import(_)) => {
            if same_target(existing.bound, entry.bound) {
                return None; // a repeated import: the first one wins, the copy is reported unused
            }
            Some(format!("`{name}` is imported from two different places"))
        }
        _ => None,
    };
    if conflict.is_none() {
        map.insert(name.to_string(), entry);
    }
    conflict
}

fn same_target(a: Bound, b: Bound) -> bool {
    match (a, b) {
        (Bound::Item(x), Bound::Item(y)) => x.id == y.id,
        (Bound::Module(x), Bound::Module(y)) => x.name == y.name,
        (Bound::Unknown, _) | (_, Bound::Unknown) => true,
        _ => false,
    }
}

/// Finds the longest prefix of the path that names a module. The path either
/// is that module, or names one item at its top level.
fn resolve_use<'a>(
    u: &Use,
    me: &ModuleItems,
    all: &'a HashMap<String, ModuleItems>,
    diags: &mut Vec<Diagnostic>,
) -> UseTarget<'a> {
    let names: Vec<&str> = u.path.iter().map(|i| i.name.as_str()).collect();
    let n = names.len();
    for k in (1..=n).rev() {
        let Some(module) = all.get(&names[..k].join(".")) else {
            continue;
        };
        if k == n {
            return UseTarget::Module(module);
        }
        if k + 1 < n {
            let d = Diagnostic::error(
                codes::UNKNOWN_NAME,
                u.path[k + 1].span,
                format!(
                    "`{}` is not a module, so nothing can be imported from it",
                    names[k]
                ),
            )
            .with_help(format!(
                "import `{}` and write `{}.{}` where you use it",
                names[..=k].join("."),
                names[k],
                names[k + 1]
            ));
            diags.push(d);
            return UseTarget::Unknown;
        }
        if let Some(moved) = moved_from_sys(module, &u.path[..=k], all, diags) {
            return import_item(moved, &u.path[k], me, diags);
        }
        return import_item(module, &u.path[k], me, diags);
    }
    unknown_module(u, all, diags);
    UseTarget::Unknown
}

/// Where each item of the old `std.sys` lives now (Q31).
const MOVED_FROM_SYS: &[(&str, &str)] = &[
    ("Clock", "std.time"),
    ("Fs", "std.fs"),
    ("Net", "std.net"),
    ("Random", "std.random"),
];

/// E0200 with a fix for `use std.sys.Fs`: the item moved to its own module.
/// Returns that module, so the import still resolves.
fn moved_from_sys<'a>(
    module: &ModuleItems,
    path: &[Ident],
    all: &'a HashMap<String, ModuleItems>,
    diags: &mut Vec<Diagnostic>,
) -> Option<&'a ModuleItems> {
    let (name, prefix) = path.split_last()?;
    if module.name != "std.sys" || prefix.is_empty() {
        return None;
    }
    let (_, target) = MOVED_FROM_SYS.iter().find(|(n, _)| *n == name.name)?;
    let span = prefix[0].span.to(prefix[prefix.len() - 1].span);
    let d = Diagnostic::error(
        codes::UNKNOWN_NAME,
        span,
        format!("`std.sys.{}` moved to `{target}.{}`", name.name, name.name),
    )
    .with_replacement(span, *target, format!("import it from `{target}`"));
    diags.push(d);
    all.get(*target)
}

fn import_item<'a>(
    module: &'a ModuleItems,
    name: &Ident,
    me: &ModuleItems,
    diags: &mut Vec<Diagnostic>,
) -> UseTarget<'a> {
    let ty = module.types.get(&name.name);
    let value = module.values.get(&name.name);
    let Some(item) = ty.or(value) else {
        if module.parse_ok {
            diags.push(missing_item(module, name, me));
        }
        return UseTarget::Unknown;
    };
    if !item.public && module.name != me.name {
        diags.push(private_item(module, name));
        return UseTarget::Unknown;
    }
    UseTarget::Items { ty, value }
}

/// E0200 for `module.name` when the module has no such item.
pub(crate) fn missing_item(module: &ModuleItems, name: &Ident, me: &ModuleItems) -> Diagnostic {
    let visible = |item: &&Item| item.public || module.name == me.name;
    let candidates = module
        .types
        .values()
        .chain(module.values.values())
        .filter(visible)
        .map(|item| item.name.as_str());
    let d = Diagnostic::error(
        codes::UNKNOWN_NAME,
        name.span,
        format!("module `{}` has no item `{}`", module.name, name.name),
    );
    with_suggestion(d, name.span, closest(&name.name, candidates))
}

pub(crate) fn private_item(module: &ModuleItems, name: &Ident) -> Diagnostic {
    Diagnostic::error(
        codes::UNKNOWN_NAME,
        name.span,
        format!("`{}` is private to module `{}`", name.name, module.name),
    )
    .with_help(format!(
        "mark it `pub` (with an `intent`) in `{}` to use it here",
        module.name
    ))
}

fn unknown_module(u: &Use, all: &HashMap<String, ModuleItems>, diags: &mut Vec<Diagnostic>) {
    let last = if u.path.len() > 1 {
        u.path.len() - 2
    } else {
        0
    };
    let span = u.path[0].span.to(u.path[last].span);
    let name = u.path[..=last]
        .iter()
        .map(|i| i.name.as_str())
        .collect::<Vec<_>>()
        .join(".");
    let d = Diagnostic::error(
        codes::UNKNOWN_MODULE,
        span,
        format!("unknown module `{name}`"),
    );
    let suggestion = closest(&name, all.keys().map(String::as_str));
    let d = match suggestion {
        Some(_) => with_suggestion(d, span, suggestion),
        None => d.with_help(
            "a module is a `.writ` file under the source root: `a/b.writ` is module `a.b`",
        ),
    };
    diags.push(d);
}

/// Adds a "did you mean" help and fix when there is one unambiguous candidate.
pub(crate) fn with_suggestion(d: Diagnostic, span: Span, suggestion: Option<&str>) -> Diagnostic {
    match suggestion {
        Some(s) => d
            .with_help(format!("did you mean `{s}`?"))
            .with_replacement(span, s, format!("replace with `{s}`")),
        None => d.with_help("check the spelling, or import it with `use`"),
    }
}
