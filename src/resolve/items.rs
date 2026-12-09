//! Module-level items of every module, split by namespace. Built before any
//! body is walked, so an item can be used before the line that declares it.

use super::{Def, DefId};
use crate::ast::*;
use crate::diagnostic::{Diagnostic, codes};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemKind {
    Fn,
    ExternFn,
    Const,
    Record,
    Enum,
    TypeAlias,
    Interface,
    ExternType,
    Variant,
}

impl ItemKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ItemKind::Fn => "fn",
            ItemKind::ExternFn => "extern fn",
            ItemKind::Const => "const",
            ItemKind::Record => "record",
            ItemKind::Enum => "enum",
            ItemKind::TypeAlias => "type",
            ItemKind::Interface => "interface",
            ItemKind::ExternType => "extern type",
            ItemKind::Variant => "variant",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub id: DefId,
    pub name: String,
    pub module: String,
    pub kind: ItemKind,
    pub public: bool,
    /// Named fields of a record or of a variant with a `{ ... }` payload.
    pub fields: Option<Vec<String>>,
}

pub(crate) struct ModuleItems {
    pub name: String,
    pub parse_ok: bool,
    /// Records, enums, aliases, interfaces and extern types.
    pub types: HashMap<String, Item>,
    /// Functions, constants, variants, and records (as constructors).
    pub values: HashMap<String, Item>,
    /// Variants of each enum, by enum name.
    pub variants: HashMap<String, Vec<Item>>,
    pub defs: Vec<Def>,
}

impl ModuleItems {
    pub(crate) fn item_id(&self, name: &str) -> DefId {
        DefId(format!("{}::{name}", self.name))
    }
}

struct Builder<'a> {
    items: ModuleItems,
    diags: &'a mut Vec<Diagnostic>,
}

/// Collects the items of `module`. Duplicate definitions are reported as E0205.
pub(crate) fn collect(
    name: &str,
    module: &Module,
    parse_ok: bool,
    diags: &mut Vec<Diagnostic>,
) -> ModuleItems {
    let mut b = Builder {
        items: ModuleItems {
            name: name.to_string(),
            parse_ok,
            types: HashMap::new(),
            values: HashMap::new(),
            variants: HashMap::new(),
            defs: Vec::new(),
        },
        diags,
    };
    for decl in &module.decls {
        b.decl(decl);
    }
    b.items
}

impl Builder<'_> {
    fn decl(&mut self, decl: &Decl) {
        let public = decl.public;
        match &decl.kind {
            DeclKind::Fn(f) => self.value(&f.sig.name, ItemKind::Fn, public, None),
            DeclKind::ExternFn(sig) => self.value(&sig.name, ItemKind::ExternFn, public, None),
            DeclKind::Const(c) => self.value(&c.name, ItemKind::Const, public, None),
            DeclKind::TypeAlias(t) => match &t.owner {
                Some(owner) => self.nested(owner, &t.name, ItemKind::TypeAlias, public, None),
                None => {
                    self.ty(&t.name, ItemKind::TypeAlias, public, None);
                }
            },
            DeclKind::ExternType(t) => match &t.owner {
                Some(owner) => self.nested(owner, &t.name, ItemKind::ExternType, public, None),
                None => {
                    self.ty(&t.name, ItemKind::ExternType, public, None);
                }
            },
            DeclKind::Record(r) => match &r.owner {
                Some(owner) => {
                    let id = sub_id(&self.items.item_id(&owner.name), &r.name.name);
                    let fields = self.fields(&id, &r.fields, public);
                    self.nested(owner, &r.name, ItemKind::Record, public, Some(fields));
                }
                None => {
                    let id = self.items.item_id(&r.name.name);
                    let fields = self.fields(&id, &r.fields, public);
                    if self.ty(&r.name, ItemKind::Record, public, Some(fields.clone())) {
                        self.insert_value(&r.name, ItemKind::Record, public, Some(fields), false);
                    }
                }
            },
            DeclKind::Enum(e) => {
                match &e.owner {
                    Some(owner) => self.nested(owner, &e.name, ItemKind::Enum, public, None),
                    None => {
                        self.ty(&e.name, ItemKind::Enum, public, None);
                    }
                }
                self.variants(e, public);
            }
            DeclKind::Interface(i) => {
                self.ty(&i.name, ItemKind::Interface, public, None);
                let owner = self.items.item_id(&i.name.name);
                for m in &i.methods {
                    self.def(sub_id(&owner, &m.name.name), &m.name, "method", public);
                }
            }
            DeclKind::Impl(imp) => {
                let owner = self.items.item_id(&type_head(&imp.target));
                for m in &imp.methods {
                    let mut id = sub_id(&owner, &m.decl.sig.name.name);
                    while self.items.defs.iter().any(|d| d.id == id) {
                        id = DefId(format!("{}'", id.0));
                    }
                    self.def(id, &m.decl.sig.name, "method", m.public);
                }
            }
            DeclKind::Test(_) => {}
        }
    }

    /// `type Owner.Name`: stored in `types` under the key `Owner.Name`, which
    /// no plain identifier can collide with.
    fn nested(
        &mut self,
        owner: &Ident,
        name: &Ident,
        kind: ItemKind,
        public: bool,
        fields: Option<Vec<String>>,
    ) {
        let key = nested_key(&owner.name, &name.name);
        if self.items.types.contains_key(&key) {
            self.duplicate(name);
            return;
        }
        let id = sub_id(&self.items.item_id(&owner.name), &name.name);
        self.def(id.clone(), name, kind.as_str(), public);
        let item = Item {
            id,
            name: key.clone(),
            module: self.items.name.clone(),
            kind,
            public,
            fields,
        };
        self.items.types.insert(key, item);
    }

    fn variants(&mut self, e: &EnumDecl, public: bool) {
        let (owner, key) = match &e.owner {
            Some(o) => (
                sub_id(&self.items.item_id(&o.name), &e.name.name),
                nested_key(&o.name, &e.name.name),
            ),
            None => (self.items.item_id(&e.name.name), e.name.name.clone()),
        };
        let mut list = Vec::new();
        for v in &e.variants {
            let id = sub_id(&owner, &v.name.name);
            let fields = match &v.payload {
                VariantPayload::Fields(fields) => Some(self.fields(&id, fields, public)),
                _ => None,
            };
            self.def(id.clone(), &v.name, "variant", public);
            let item = Item {
                id,
                name: v.name.name.clone(),
                module: self.items.name.clone(),
                kind: ItemKind::Variant,
                public,
                fields,
            };
            if self.check_free(&v.name, false) {
                self.items.values.insert(v.name.name.clone(), item.clone());
            }
            list.push(item);
        }
        self.items.variants.insert(key, list);
    }

    fn fields(&mut self, owner: &DefId, fields: &[FieldDecl], public: bool) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for f in fields {
            if names.contains(&f.name.name) {
                self.duplicate(&f.name);
                continue;
            }
            names.push(f.name.name.clone());
            self.def(sub_id(owner, &f.name.name), &f.name, "field", public);
        }
        names
    }

    fn ty(
        &mut self,
        name: &Ident,
        kind: ItemKind,
        public: bool,
        fields: Option<Vec<String>>,
    ) -> bool {
        if !self.check_free(name, true) {
            return false;
        }
        let item = self.item(name, kind, public, fields);
        self.def(item.id.clone(), name, kind.as_str(), public);
        self.items.types.insert(name.name.clone(), item);
        true
    }

    fn value(&mut self, name: &Ident, kind: ItemKind, public: bool, fields: Option<Vec<String>>) {
        self.insert_value(name, kind, public, fields, true);
    }

    fn insert_value(
        &mut self,
        name: &Ident,
        kind: ItemKind,
        public: bool,
        fields: Option<Vec<String>>,
        new_def: bool,
    ) {
        if !self.check_free(name, false) {
            return;
        }
        let item = self.item(name, kind, public, fields);
        if new_def {
            self.def(item.id.clone(), name, kind.as_str(), public);
        }
        self.items.values.insert(name.name.clone(), item);
    }

    fn item(
        &self,
        name: &Ident,
        kind: ItemKind,
        public: bool,
        fields: Option<Vec<String>>,
    ) -> Item {
        Item {
            id: self.items.item_id(&name.name),
            name: name.name.clone(),
            module: self.items.name.clone(),
            kind,
            public,
            fields,
        }
    }

    /// Reports E0205 and returns false if `name` is already taken in its namespace.
    fn check_free(&mut self, name: &Ident, is_type: bool) -> bool {
        let map = if is_type {
            &self.items.types
        } else {
            &self.items.values
        };
        if map.contains_key(&name.name) {
            self.duplicate(name);
            return false;
        }
        true
    }

    fn duplicate(&mut self, name: &Ident) {
        let d = Diagnostic::error(
            codes::DUPLICATE_DEFINITION,
            name.span,
            format!("`{}` is defined more than once", name.name),
        )
        .with_help("every name is defined once per scope: rename or remove one of the definitions");
        self.diags.push(d);
    }

    fn def(&mut self, id: DefId, name: &Ident, kind: &'static str, public: bool) {
        self.items.defs.push(Def {
            id,
            name: name.name.clone(),
            kind,
            public,
            span: name.span,
        });
    }
}

/// Key of a nested type in `ModuleItems::types`.
pub(crate) fn nested_key(owner: &str, name: &str) -> String {
    format!("{owner}.{name}")
}

fn sub_id(owner: &DefId, name: &str) -> DefId {
    DefId(format!("{}::{name}", owner.0))
}

/// `Ledger` for `Ledger`, `bank.Account` for `bank.Account<T>`.
fn type_head(ty: &Type) -> String {
    match &ty.kind {
        TypeKind::Named { path, .. } => path
            .iter()
            .map(|i| i.name.as_str())
            .collect::<Vec<_>>()
            .join("."),
        TypeKind::Refined { base, .. } => type_head(base),
        TypeKind::Fn { .. } | TypeKind::Error => "_".to_string(),
    }
}
