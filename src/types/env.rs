//! The global typing environment: every item of every module by DefId, every
//! `impl`, and the translation of AST types into `Ty` through the resolution.

use super::TypeInput;
use super::ty::{self, Ty};
use crate::ast::*;
use crate::resolve::DefId;
use crate::span::Span;
use std::collections::HashMap;

pub(crate) enum Item<'a> {
    Fn {
        module: usize,
        sig: &'a FnSig,
    },
    Const {
        module: usize,
        decl: &'a ConstDecl,
    },
    Record {
        module: usize,
        decl: &'a RecordDecl,
    },
    Enum {
        module: usize,
        decl: &'a EnumDecl,
    },
    Variant {
        module: usize,
        enum_id: DefId,
        decl: &'a EnumDecl,
        index: usize,
    },
    Alias {
        module: usize,
        decl: &'a TypeAlias,
    },
    Extern {
        module: usize,
        decl: &'a ExternType,
    },
    Interface {
        module: usize,
        decl: &'a InterfaceDecl,
    },
}

pub(crate) struct ModuleEnv<'a> {
    pub ast: &'a Module,
    pub src: &'a str,
    /// What each resolved name points to, by the span of the name.
    pub refs: HashMap<Span, DefId>,
    /// Kind of each local binding (`let`, `var`, `param`...), by its id.
    pub local_kinds: HashMap<String, &'static str>,
    /// The type of each expression, once the module is type checked.
    pub types: HashMap<Span, Ty>,
    /// Primitive values accepted as interface values, by span.
    pub coercions: HashMap<Span, Ty>,
}

pub(crate) struct ImplInfo<'a> {
    pub module: usize,
    pub decl: &'a ImplDecl,
    pub target: Option<DefId>,
    pub iface: Option<DefId>,
}

/// A method found on a type, with what is needed to instantiate it.
pub(crate) struct MethodRef<'a> {
    pub module: usize,
    pub sig: &'a FnSig,
    /// Generic parameters of the impl or interface that owns the method.
    pub owner_generics: Vec<String>,
    /// The type of `self`, in terms of `owner_generics`.
    pub owner_ty: Ty,
    /// For a method declared by an interface: the id of its `Self`, which
    /// stands for the receiver's type.
    pub self_param: Option<String>,
    /// For a method a record, enum or `List` gets from its fields (`Ord`):
    /// the interface, whose bound the receiver must satisfy.
    pub derived: Option<DefId>,
}

/// Interfaces records and enums implement when all their fields do (D113).
pub(crate) const DERIVED: [&str; 5] = [ty::ORD, ty::EQ, ty::HASH, ty::TO_DATA, ty::FROM_DATA];

pub(crate) struct Env<'a> {
    pub modules: Vec<ModuleEnv<'a>>,
    pub module_names: Vec<String>,
    pub items: HashMap<DefId, Item<'a>>,
    pub impls: Vec<ImplInfo<'a>>,
    /// Interfaces each generic parameter is bound by (`T: Eq + Hash`), by parameter id.
    pub bounds: HashMap<String, Vec<DefId>>,
    /// The `Self` of each impl, by (module, its local id): the impl's target.
    impl_self: HashMap<(usize, String), &'a Type>,
    /// The id of each interface's `Self` parameter.
    pub iface_self: HashMap<DefId, String>,
}

fn item_id(module: &str, path: &[&str]) -> DefId {
    DefId(format!("{module}::{}", path.join("::")))
}

impl<'a> Env<'a> {
    pub(crate) fn build(inputs: &[TypeInput<'a>]) -> Env<'a> {
        let mut env = Env {
            modules: Vec::new(),
            module_names: inputs.iter().map(|m| m.name.to_string()).collect(),
            items: HashMap::new(),
            impls: Vec::new(),
            bounds: HashMap::new(),
            impl_self: HashMap::new(),
            iface_self: HashMap::new(),
        };
        for m in inputs {
            let mut refs = HashMap::new();
            let mut local_kinds = HashMap::new();
            if let Some(res) = m.resolution {
                for r in &res.references {
                    refs.insert(r.span, r.target.clone());
                }
                for l in &res.locals {
                    local_kinds.insert(l.id.0.clone(), l.kind);
                }
            }
            env.modules.push(ModuleEnv {
                ast: m.ast,
                src: m.src,
                refs,
                local_kinds,
                types: HashMap::new(),
                coercions: HashMap::new(),
            });
        }
        for (i, m) in inputs.iter().enumerate() {
            if m.resolution.is_some() {
                env.collect(i, m.name, m.ast);
            }
        }
        // Impl targets are found through `lower`, which needs every item.
        for (i, m) in inputs.iter().enumerate() {
            if m.resolution.is_some() {
                env.collect_impls(i, m.ast);
            }
        }
        env
    }

    /// Attaches the expression types found by the type checker, one output per module.
    pub(crate) fn with_types(mut self, typed: &mut [super::TypeOutput]) -> Self {
        for (m, out) in self.modules.iter_mut().zip(typed) {
            m.types = std::mem::take(&mut out.types);
            m.coercions = std::mem::take(&mut out.coercions);
        }
        self
    }

    fn collect_impls(&mut self, module: usize, ast: &'a Module) {
        for decl in &ast.decls {
            for generics in decl_generics(&decl.kind) {
                self.collect_bounds(module, generics);
            }

            if let DeclKind::Interface(i) = &decl.kind {
                let def = item_id(&self.module_names[module], &[&i.name.name]);
                let id = format!("{module}#local:{}", i.name.span.lo);
                self.iface_self.insert(def, id);
            }
            if let DeclKind::Impl(imp) = &decl.kind {
                let key = (module, format!("local:{}", imp.target.span.lo));
                self.impl_self.insert(key, &imp.target);
                let target = self.head_def(module, &imp.target);
                let iface = imp
                    .interface
                    .as_ref()
                    .and_then(|t| self.head_def(module, t));
                self.impls.push(ImplInfo {
                    module,
                    decl: imp,
                    target,
                    iface,
                });
            }
        }
    }

    fn collect(&mut self, module: usize, name: &str, ast: &'a Module) {
        for decl in &ast.decls {
            match &decl.kind {
                DeclKind::Fn(f) => {
                    let id = item_id(name, &[&f.sig.name.name]);
                    self.items.insert(
                        id,
                        Item::Fn {
                            module,
                            sig: &f.sig,
                        },
                    );
                }
                DeclKind::ExternFn(sig) => {
                    self.items
                        .insert(item_id(name, &[&sig.name.name]), Item::Fn { module, sig });
                }
                DeclKind::Const(c) => {
                    self.items.insert(
                        item_id(name, &[&c.name.name]),
                        Item::Const { module, decl: c },
                    );
                }
                DeclKind::Record(r) => {
                    self.items.insert(
                        nested_id(name, r.owner.as_ref(), &r.name),
                        Item::Record { module, decl: r },
                    );
                }
                DeclKind::Enum(e) => {
                    let enum_id = nested_id(name, e.owner.as_ref(), &e.name);
                    for (index, v) in e.variants.iter().enumerate() {
                        let id = DefId(format!("{}::{}", enum_id.0, v.name.name));
                        let enum_id = enum_id.clone();
                        self.items.insert(
                            id,
                            Item::Variant {
                                module,
                                enum_id,
                                decl: e,
                                index,
                            },
                        );
                    }
                    self.items.insert(enum_id, Item::Enum { module, decl: e });
                }
                DeclKind::TypeAlias(t) => {
                    let id = nested_id(name, t.owner.as_ref(), &t.name);
                    self.items.insert(id, Item::Alias { module, decl: t });
                }
                DeclKind::ExternType(t) => {
                    let id = nested_id(name, t.owner.as_ref(), &t.name);
                    self.items.insert(id, Item::Extern { module, decl: t });
                }
                DeclKind::Interface(i) => {
                    self.items.insert(
                        item_id(name, &[&i.name.name]),
                        Item::Interface { module, decl: i },
                    );
                }
                DeclKind::Impl(_) | DeclKind::Test(_) => {}
            }
        }
    }

    fn collect_bounds(&mut self, module: usize, generics: &[GenericParam]) {
        for (id, g) in self.generic_ids(module, generics).into_iter().zip(generics) {
            let bounds: Vec<DefId> = g
                .bounds
                .iter()
                .filter_map(|b| self.head_def(module, b))
                .collect();
            if !bounds.is_empty() {
                self.bounds.insert(id, bounds);
            }
        }
    }

    /// True if `ty` satisfies the bound `iface`: it implements it, is it, or is
    /// a generic parameter bound by it. Unknown types satisfy everything.
    pub(crate) fn satisfies(&self, ty: &Ty, iface: &DefId) -> bool {
        self.satisfies_seen(ty, iface, &mut Vec::new())
    }

    /// `satisfies`, assuming the types in `seen` do (a recursive type
    /// derives an interface when its other fields do).
    fn satisfies_seen(&self, ty: &Ty, iface: &DefId, seen: &mut Vec<DefId>) -> bool {
        match ty {
            Ty::Named(def, args) => {
                def == iface || self.implements(def, iface) || self.derives(def, args, iface, seen)
            }
            Ty::Param(id, _) => self.bounds.get(id).is_some_and(|b| b.contains(iface)),
            Ty::Var(_) | Ty::Error => true,
            Ty::Fn(..) => false,
        }
    }

    /// True when a record, enum or `List` gets `iface` from its fields (and
    /// a `Map` gets `Eq` from its keys and values).
    fn derives(&self, def: &DefId, args: &[Ty], iface: &DefId, seen: &mut Vec<DefId>) -> bool {
        if !DERIVED.contains(&iface.0.as_str()) {
            return false;
        }
        let unordered = def.0 == ty::MAP || def.0 == ty::SET;
        let data = iface.0 == ty::TO_DATA || iface.0 == ty::FROM_DATA;
        if def.0 == ty::LIST || (unordered && (iface.0 == ty::EQ || data)) {
            return args.iter().all(|a| self.satisfies_seen(a, iface, seen));
        }
        if seen.contains(def) {
            return true;
        }
        let map = self.subst_for(def, args);
        let fields: Vec<Ty> = match self.items.get(def) {
            Some(Item::Record { module, decl }) => decl
                .fields
                .iter()
                .map(|f| self.lower(*module, &f.ty))
                .collect(),
            Some(Item::Enum { module, decl }) => decl
                .variants
                .iter()
                .flat_map(|v| match &v.payload {
                    VariantPayload::Unit => Vec::new(),
                    VariantPayload::Positional(t) => vec![self.lower(*module, t)],
                    VariantPayload::Fields(fs) => {
                        fs.iter().map(|f| self.lower(*module, &f.ty)).collect()
                    }
                })
                .collect(),
            _ => return false,
        };
        seen.push(def.clone());
        let all = fields
            .iter()
            .all(|f| self.satisfies_seen(&f.subst(&map), iface, seen));
        seen.pop();
        all
    }

    /// True when an interface's methods mention `Self` beyond the receiver:
    /// its values could not say which type `Self` is, so it is only a bound.
    pub(crate) fn uses_self(&self, iface: &DefId) -> bool {
        let Some(Item::Interface { module, decl }) = self.items.get(iface) else {
            return false;
        };
        let Some(id) = self.iface_self.get(iface) else {
            return false;
        };
        let mentions = |t: &Ty| t.mentions(id);
        decl.methods.iter().any(|sig| {
            sig.params.iter().any(|p| match p {
                Param::Named { ty, .. } => mentions(&self.lower(*module, ty)),
                _ => false,
            }) || sig
                .ret
                .as_ref()
                .is_some_and(|r| mentions(&self.lower(*module, r)))
        })
    }

    /// The definition a type names, looking through aliases.
    pub(crate) fn head_def(&self, module: usize, ty: &Type) -> Option<DefId> {
        match self.lower(module, ty) {
            Ty::Named(def, _) => Some(def),
            _ => None,
        }
    }

    pub(crate) fn def_at(&self, module: usize, span: Span) -> Option<&DefId> {
        self.modules[module].refs.get(&span)
    }

    /// Unique ids of the generic parameters `generics` declared in `module`.
    pub(crate) fn generic_ids(&self, module: usize, generics: &[GenericParam]) -> Vec<String> {
        generics
            .iter()
            .map(|g| format!("{module}#local:{}", g.name.span.lo))
            .collect()
    }

    fn generic_params(&self, module: usize, generics: &[GenericParam]) -> Vec<Ty> {
        self.generic_ids(module, generics)
            .into_iter()
            .zip(generics)
            .map(|(id, g)| Ty::Param(id, g.name.name.clone()))
            .collect()
    }

    /// Generic parameters of a type item, as `Param` types.
    pub(crate) fn type_params(&self, def: &DefId) -> Vec<Ty> {
        match self.items.get(def) {
            Some(Item::Record { module, decl }) => self.generic_params(*module, &decl.generics),
            Some(Item::Enum { module, decl }) => self.generic_params(*module, &decl.generics),
            Some(Item::Extern { module, decl }) => self.generic_params(*module, &decl.generics),
            Some(Item::Interface { module, decl }) => self.generic_params(*module, &decl.generics),
            _ => Vec::new(),
        }
    }

    /// `T` in `Option<T>` mapped to `args`.
    pub(crate) fn subst_for(&self, def: &DefId, args: &[Ty]) -> HashMap<String, Ty> {
        self.type_params(def)
            .into_iter()
            .zip(args.iter().cloned().chain(std::iter::repeat(Ty::Error)))
            .filter_map(|(p, a)| match p {
                Ty::Param(id, _) => Some((id, a)),
                _ => None,
            })
            .collect()
    }

    /// Translates an AST type written in `module` into a `Ty`.
    pub(crate) fn lower(&self, module: usize, ty: &Type) -> Ty {
        match &ty.kind {
            TypeKind::Named { path, args } => {
                let args: Vec<Ty> = args.iter().map(|a| self.lower(module, a)).collect();
                let refs = &self.modules[module].refs;
                let Some((ident, def)) = path
                    .iter()
                    .rev()
                    .find_map(|i| refs.get(&i.span).map(|d| (i, d)))
                else {
                    return Ty::Error;
                };
                if def.0.starts_with("local:") {
                    if let Some(target) = self.impl_self.get(&(module, def.0.clone())) {
                        return self.lower(module, target);
                    }
                    return Ty::Param(format!("{module}#{}", def.0), ident.name.clone());
                }
                match self.items.get(def) {
                    Some(Item::Alias { module: m, decl }) => {
                        let target = self.lower(*m, &decl.ty);
                        let map = self
                            .generic_ids(*m, &decl.generics)
                            .into_iter()
                            .zip(args.into_iter().chain(std::iter::repeat(Ty::Error)))
                            .collect();
                        target.subst(&map)
                    }
                    Some(
                        Item::Record { .. }
                        | Item::Enum { .. }
                        | Item::Extern { .. }
                        | Item::Interface { .. },
                    ) => {
                        let expected = self.type_params(def).len();
                        let mut args = args;
                        args.resize(expected, Ty::Error);
                        Ty::Named(def.clone(), args)
                    }
                    _ => Ty::Error,
                }
            }
            TypeKind::Fn { params, ret } => Ty::Fn(
                params.iter().map(|p| self.lower(module, p)).collect(),
                Box::new(self.lower(module, ret)),
            ),
            TypeKind::Refined { base, .. } => self.lower(module, base),
            TypeKind::Error => Ty::Error,
        }
    }

    pub(crate) fn is_interface(&self, def: &DefId) -> bool {
        matches!(self.items.get(def), Some(Item::Interface { .. }))
    }

    pub(crate) fn implements(&self, ty: &DefId, iface: &DefId) -> bool {
        self.impls
            .iter()
            .any(|i| i.target.as_ref() == Some(ty) && i.iface.as_ref() == Some(iface))
    }

    /// Every method callable on values of type `def`: from its impls, or from
    /// its declaration if it is an interface.
    pub(crate) fn methods(&self, def: &DefId) -> Vec<MethodRef<'a>> {
        let mut out = Vec::new();
        for imp in self.impls.iter().filter(|i| i.target.as_ref() == Some(def)) {
            let owner_ty = self.lower(imp.module, &imp.decl.target);
            let owner_generics = self.generic_ids(imp.module, &imp.decl.generics);
            for m in &imp.decl.methods {
                out.push(MethodRef {
                    module: imp.module,
                    sig: &m.decl.sig,
                    owner_generics: owner_generics.clone(),
                    owner_ty: owner_ty.clone(),
                    self_param: None,
                    derived: None,
                });
            }
        }
        let derives = matches!(
            self.items.get(def),
            Some(Item::Record { .. } | Item::Enum { .. })
        ) || def.0 == ty::LIST;
        for iface in DERIVED.iter().map(|i| DefId(i.to_string())) {
            if !derives || self.implements(def, &iface) {
                continue;
            }
            let Some(Item::Interface { module, decl }) = self.items.get(&iface) else {
                continue;
            };
            let owner_generics = match self.items.get(def) {
                Some(Item::Record { module, decl }) => self.generic_ids(*module, &decl.generics),
                Some(Item::Enum { module, decl }) => self.generic_ids(*module, &decl.generics),
                Some(Item::Extern { module, decl }) => self.generic_ids(*module, &decl.generics),
                _ => Vec::new(),
            };
            for sig in &decl.methods {
                out.push(MethodRef {
                    module: *module,
                    sig,
                    owner_generics: owner_generics.clone(),
                    owner_ty: Ty::Named(def.clone(), self.type_params(def)),
                    self_param: self.iface_self.get(&iface).cloned(),
                    derived: Some(iface.clone()),
                });
            }
        }
        if let Some(Item::Interface { module, decl }) = self.items.get(def) {
            let owner_ty = Ty::Named(def.clone(), self.type_params(def));
            let owner_generics = self.generic_ids(*module, &decl.generics);
            for sig in &decl.methods {
                out.push(MethodRef {
                    module: *module,
                    sig,
                    owner_generics: owner_generics.clone(),
                    owner_ty: owner_ty.clone(),
                    self_param: self.iface_self.get(def).cloned(),
                    derived: None,
                });
            }
        }
        out
    }

    /// Named fields of a record or of a variant, with their types in terms of
    /// the owner's generic parameters.
    pub(crate) fn fields(&self, def: &DefId) -> Option<Vec<(String, Ty)>> {
        let (module, fields) = match self.items.get(def)? {
            Item::Record { module, decl } => (*module, &decl.fields),
            Item::Variant {
                module,
                decl,
                index,
                ..
            } => match &decl.variants[*index].payload {
                VariantPayload::Fields(fields) => (*module, fields),
                _ => return None,
            },
            _ => return None,
        };
        Some(
            fields
                .iter()
                .map(|f| (f.name.name.clone(), self.lower(module, &f.ty)))
                .collect(),
        )
    }
}

/// Every generic parameter list declared by a declaration, methods included.
fn decl_generics(kind: &DeclKind) -> Vec<&Vec<GenericParam>> {
    match kind {
        DeclKind::Fn(f) => vec![&f.sig.generics],
        DeclKind::ExternFn(sig) => vec![&sig.generics],
        DeclKind::Record(r) => vec![&r.generics],
        DeclKind::Enum(e) => vec![&e.generics],
        DeclKind::TypeAlias(t) => vec![&t.generics],
        DeclKind::ExternType(t) => vec![&t.generics],
        DeclKind::Interface(i) => {
            let mut out = vec![&i.generics];
            out.extend(i.methods.iter().map(|m| &m.generics));
            out
        }
        DeclKind::Impl(imp) => {
            let mut out = vec![&imp.generics];
            out.extend(imp.methods.iter().map(|m| &m.decl.sig.generics));
            out
        }
        DeclKind::Const(_) | DeclKind::Test(_) => Vec::new(),
    }
}

fn nested_id(module: &str, owner: Option<&Ident>, name: &Ident) -> DefId {
    match owner {
        Some(owner) => item_id(module, &[&owner.name, &name.name]),
        None => item_id(module, &[&name.name]),
    }
}
