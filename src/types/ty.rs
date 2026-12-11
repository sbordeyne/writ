//! Types and unification. A type is a named type applied to arguments, a
//! function type, a generic parameter, or an inference variable. Refinements
//! are erased here; they are verified in M4 and M5.

use crate::resolve::DefId;
use std::collections::HashMap;
use std::fmt;

pub const INT: &str = "std.prelude::Int";
pub const FLOAT: &str = "std.prelude::Float";
pub const BOOL: &str = "std.prelude::Bool";
pub const STRING: &str = "std.prelude::String";
pub const UNIT: &str = "std.prelude::Unit";
pub const LIST: &str = "std.prelude::List";
pub const OPTION: &str = "std.prelude::Option";
pub const RESULT: &str = "std.prelude::Result";
pub const RANGE: &str = "std.prelude::Range";
pub const ORD: &str = "std.prelude::Ord";
pub const EQ: &str = "std.prelude::Eq";
pub const HASH: &str = "std.prelude::Hash";
pub const NUM: &str = "std.prelude::Num";
pub const TO_DATA: &str = "std.data::ToData";
pub const FROM_DATA: &str = "std.data::FromData";
pub const DATA: &str = "std.data::Data";
pub const MAP: &str = "std.collections::Map";
pub const SET: &str = "std.collections::Set";
pub const BYTES: &str = "std.prelude::Bytes";
pub const ORDERING: &str = "std.prelude::Ordering";

#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    Named(DefId, Vec<Ty>),
    Fn(Vec<Ty>, Box<Ty>),
    /// A generic parameter: its unique id and its name.
    Param(String, String),
    /// An inference variable.
    Var(u32),
    /// The type of something already reported as broken. Unifies with anything.
    Error,
}

impl Ty {
    pub fn named(id: &str, args: Vec<Ty>) -> Ty {
        Ty::Named(DefId(id.to_string()), args)
    }

    pub fn prim(id: &str) -> Ty {
        Ty::named(id, Vec::new())
    }

    pub fn is(&self, id: &str) -> bool {
        matches!(self, Ty::Named(d, _) if d.0 == id)
    }

    /// Replaces generic parameters by the types in `map`.
    /// True when the generic parameter `id` occurs in the type.
    pub fn mentions(&self, id: &str) -> bool {
        match self {
            Ty::Named(_, args) => args.iter().any(|a| a.mentions(id)),
            Ty::Fn(params, ret) => params.iter().any(|p| p.mentions(id)) || ret.mentions(id),
            Ty::Param(p, _) => p == id,
            Ty::Var(_) | Ty::Error => false,
        }
    }

    pub fn subst(&self, map: &HashMap<String, Ty>) -> Ty {
        match self {
            Ty::Named(d, args) => Ty::Named(d.clone(), args.iter().map(|a| a.subst(map)).collect()),
            Ty::Fn(params, ret) => Ty::Fn(
                params.iter().map(|p| p.subst(map)).collect(),
                Box::new(ret.subst(map)),
            ),
            Ty::Param(id, _) => map.get(id).cloned().unwrap_or_else(|| self.clone()),
            Ty::Var(_) | Ty::Error => self.clone(),
        }
    }

    pub fn has_var(&self) -> bool {
        match self {
            Ty::Named(_, args) => args.iter().any(Ty::has_var),
            Ty::Fn(params, ret) => params.iter().any(Ty::has_var) || ret.has_var(),
            Ty::Var(_) => true,
            Ty::Param(..) | Ty::Error => false,
        }
    }

    /// True if the type is fully known: no inference variable, no error.
    pub fn is_known(&self) -> bool {
        !self.has_var() && !self.has_error()
    }

    fn has_error(&self) -> bool {
        match self {
            Ty::Named(_, args) => args.iter().any(Ty::has_error),
            Ty::Fn(params, ret) => params.iter().any(Ty::has_error) || ret.has_error(),
            Ty::Error => true,
            Ty::Param(..) | Ty::Var(_) => false,
        }
    }
}

/// `std.db::Db::Error` is written `Db.Error`; `bank::Account` is `Account`.
pub fn short_name(id: &DefId) -> String {
    let path =
        id.0.split_once("::")
            .map_or(id.0.as_str(), |(_, rest)| rest);
    path.replace("::", ".")
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |f: &mut fmt::Formatter<'_>, items: &[Ty]| -> fmt::Result {
            for (i, t) in items.iter().enumerate() {
                if i > 0 {
                    write!(f, ", ")?;
                }
                write!(f, "{t}")?;
            }
            Ok(())
        };
        match self {
            Ty::Named(d, args) => {
                write!(f, "{}", short_name(d))?;
                if !args.is_empty() {
                    write!(f, "<")?;
                    list(f, args)?;
                    write!(f, ">")?;
                }
                Ok(())
            }
            Ty::Fn(params, ret) => {
                write!(f, "fn(")?;
                list(f, params)?;
                write!(f, ") -> {ret}")
            }
            Ty::Param(_, name) => write!(f, "{name}"),
            Ty::Var(_) => write!(f, "_"),
            Ty::Error => write!(f, "?"),
        }
    }
}

/// Inference variables and their solutions.
#[derive(Default)]
pub struct Infer {
    vars: Vec<Option<Ty>>,
}

impl Infer {
    pub fn fresh(&mut self) -> Ty {
        self.vars.push(None);
        Ty::Var(self.vars.len() as u32 - 1)
    }

    /// Follows solved variables at the top of `ty`.
    pub fn shallow(&self, ty: &Ty) -> Ty {
        let mut ty = ty.clone();
        while let Ty::Var(v) = ty {
            match &self.vars[v as usize] {
                Some(t) => ty = t.clone(),
                None => break,
            }
        }
        ty
    }

    /// Replaces every solved variable, deeply.
    pub fn zonk(&self, ty: &Ty) -> Ty {
        match self.shallow(ty) {
            Ty::Named(d, args) => Ty::Named(d, args.iter().map(|a| self.zonk(a)).collect()),
            Ty::Fn(params, ret) => Ty::Fn(
                params.iter().map(|p| self.zonk(p)).collect(),
                Box::new(self.zonk(&ret)),
            ),
            other => other,
        }
    }

    pub fn unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let (a, b) = (self.shallow(a), self.shallow(b));
        match (&a, &b) {
            (Ty::Error, _) | (_, Ty::Error) => true,
            (Ty::Var(x), Ty::Var(y)) if x == y => true,
            (Ty::Var(v), other) | (other, Ty::Var(v)) => {
                if self.occurs(*v, other) {
                    return false;
                }
                self.vars[*v as usize] = Some(other.clone());
                true
            }
            (Ty::Named(d1, a1), Ty::Named(d2, a2)) => {
                d1 == d2 && a1.len() == a2.len() && a1.iter().zip(a2).all(|(x, y)| self.unify(x, y))
            }
            (Ty::Fn(p1, r1), Ty::Fn(p2, r2)) => {
                p1.len() == p2.len()
                    && p1.iter().zip(p2).all(|(x, y)| self.unify(x, y))
                    && self.unify(r1, r2)
            }
            (Ty::Param(x, _), Ty::Param(y, _)) => x == y,
            _ => false,
        }
    }

    fn occurs(&self, v: u32, ty: &Ty) -> bool {
        match self.shallow(ty) {
            Ty::Var(w) => v == w,
            Ty::Named(_, args) => args.iter().any(|a| self.occurs(v, a)),
            Ty::Fn(params, ret) => params.iter().any(|p| self.occurs(v, p)) || self.occurs(v, &ret),
            Ty::Param(..) | Ty::Error => false,
        }
    }
}
