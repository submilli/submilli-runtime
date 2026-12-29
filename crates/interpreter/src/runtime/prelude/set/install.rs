//! ABI wiring for the `Set` class: the class declaration, the host fns behind
//! its vtable slots and constructor, and the store-bound class itself (vtable,
//! field names, closures; see [`crate::runtime::host_class`]). The operations
//! live in the parent module.

use crate::runtime::host::{abi_arg, abi_result};
use wasmtime::{FuncType, Linker, RefType, Store, Val, ValType};

use crate::runtime::StoreData;
use crate::runtime::host::{register_host_fn, register_host_fn_async};
use crate::runtime::host_class::{self, ACCEPTS_UNDEFINED, HostClass, HostClassSpec, SlotDecl};
use crate::runtime::intrinsic_types::{IntrinsicTypes, build_intrinsic_types};
use crate::runtime::prelude::{MODULE_NAME, closure};
use crate::{MangledName, Type};
use std::collections::BTreeMap;

/// The internal slot holding the set's state: JavaScript's `[[SetData]]`.
/// Not an identifier, so no subclass field can collide with it.
const SET_DATA: &str = "[[SetData]]";

/// The vtable slots, in vtable order.
const SLOTS: [SlotDecl; 17] = [
    SlotDecl::new("add", 1).with_parameters(ACCEPTS_UNDEFINED),
    SlotDecl::new("clear", 0),
    SlotDecl::new("delete", 1)
        .with_parameters(ACCEPTS_UNDEFINED)
        .returns_boolean(),
    SlotDecl::new("difference", 1).generic(),
    SlotDecl::new("entries", 0),
    SlotDecl::new("forEach", 1),
    SlotDecl::new("get size", 0),
    SlotDecl::new("has", 1)
        .with_parameters(ACCEPTS_UNDEFINED)
        .returns_boolean(),
    SlotDecl::new("intersection", 1).generic(),
    SlotDecl::new("isDisjointFrom", 1)
        .generic()
        .returns_boolean(),
    SlotDecl::new("isSubsetOf", 1).generic().returns_boolean(),
    SlotDecl::new("isSupersetOf", 1).generic().returns_boolean(),
    SlotDecl::new("iterator", 0),
    SlotDecl::new("keys", 0),
    SlotDecl::new("symmetricDifference", 1).generic(),
    SlotDecl::new("union", 1).generic(),
    SlotDecl::new("values", 0),
];

/// `add`'s vtable field: the subclass constructor adds values through it.
pub(super) const ADD_VTABLE_FIELD: usize = match host_class::vtable_field(&SLOTS, "add") {
    Some(field) => field,
    // Evaluated at build time: a missing slot fails the build.
    None => panic!("`Set` declares a `add` slot"),
};

/// The dispatch key of `Set#<member>`.
fn key(member: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("Set"), member)
}

pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = build_intrinsic_types(&engine)?;
    let obj = ValType::Ref(RefType::new(true, intr.object.clone().into()));
    let this = ValType::Ref(RefType::new(false, intr.object.clone().into()));
    let set = ValType::Ref(RefType::new(
        false,
        host_class::instance_type(&engine, &intr, &SLOTS)?.into(),
    ));
    let ty = |name: &str| host_class::slot_type(&engine, &intr, &SLOTS, name);

    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("add"),
        ty("add")?,
        |caller, params, results| {
            Box::pin(async move {
                *abi_result(results, 0)? =
                    super::add(caller, abi_arg(params, 0)?, abi_arg(params, 1)?).await?;
                Ok(())
            })
        },
    )?;
    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("has"),
        ty("has")?,
        |caller, params, results| {
            Box::pin(async move {
                let r = super::has(caller, abi_arg(params, 0)?, abi_arg(params, 1)?).await?;
                *abi_result(results, 0)? = Val::I32(i32::from(r));
                Ok(())
            })
        },
    )?;
    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("delete"),
        ty("delete")?,
        |caller, params, results| {
            Box::pin(async move {
                let r = super::delete(caller, abi_arg(params, 0)?, abi_arg(params, 1)?).await?;
                *abi_result(results, 0)? = Val::I32(i32::from(r));
                Ok(())
            })
        },
    )?;
    register_host_fn(
        linker,
        MODULE_NAME,
        key("clear"),
        ty("clear")?,
        |caller, params, results| {
            super::clear(caller, abi_arg(params, 0)?)?;
            *abi_result(results, 0)? = crate::runtime::prelude::undefined::value(caller)?;
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        MODULE_NAME,
        key("get size"),
        ty("get size")?,
        |caller, params, results| {
            *abi_result(results, 0)? = super::size(caller, abi_arg(params, 0)?)?;
            Ok(())
        },
    )?;
    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("forEach"),
        ty("forEach")?,
        |caller, params, results| {
            Box::pin(async move {
                let f =
                    closure::read_callback(caller, abi_arg(params, 1)?, "Set#forEach callback")?;
                super::for_each(caller, abi_arg(params, 0)?, &f).await?;
                *abi_result(results, 0)? = crate::runtime::prelude::undefined::value(caller)?;
                Ok(())
            })
        },
    )?;
    for name in ["keys", "values", "iterator"] {
        register_host_fn(
            linker,
            MODULE_NAME,
            key(name),
            ty(name)?,
            |caller, params, results| {
                *abi_result(results, 0)? = super::values(caller, abi_arg(params, 0)?)?;
                Ok(())
            },
        )?;
    }
    register_host_fn(
        linker,
        MODULE_NAME,
        key("entries"),
        ty("entries")?,
        |caller, params, results| {
            *abi_result(results, 0)? = super::entries(caller, abi_arg(params, 0)?)?;
            Ok(())
        },
    )?;

    // Algebra: `(self, other, $types) -> Set`. The type arguments are unread:
    // the result's elements are the inputs' own.
    for (name, op) in [
        ("union", AlgebraOp::Union),
        ("intersection", AlgebraOp::Intersection),
        ("difference", AlgebraOp::Difference),
        ("symmetricDifference", AlgebraOp::SymmetricDifference),
    ] {
        register_host_fn_async(
            linker,
            MODULE_NAME,
            key(name),
            ty(name)?,
            move |caller, params, results| {
                Box::pin(async move {
                    *abi_result(results, 0)? = op
                        .run(caller, abi_arg(params, 0)?, abi_arg(params, 1)?)
                        .await?;
                    Ok(())
                })
            },
        )?;
    }

    // Relations: `(self, other, $types) -> boolean`.
    for (name, rel) in [
        ("isSubsetOf", RelationOp::SubsetOf),
        ("isSupersetOf", RelationOp::SupersetOf),
        ("isDisjointFrom", RelationOp::DisjointFrom),
    ] {
        register_host_fn_async(
            linker,
            MODULE_NAME,
            key(name),
            ty(name)?,
            move |caller, params, results| {
                Box::pin(async move {
                    let r = rel
                        .run(caller, abi_arg(params, 0)?, abi_arg(params, 1)?)
                        .await?;
                    *abi_result(results, 0)? = Val::I32(i32::from(r));
                    Ok(())
                })
            },
        )?;
    }

    // `new Set(values?)`. A host constructor gets its declared default at the
    // call, so `values` is `undefined` when omitted.
    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("constructor"),
        FuncType::new(&engine, [obj.clone()], [set]),
        |caller, params, results| {
            Box::pin(async move {
                *abi_result(results, 0)? = super::construct(caller, abi_arg(params, 0)?).await?;
                Ok(())
            })
        },
    )?;
    // `super(values?)` of a subclass, on the instance its constructor made.
    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("constructor_init"),
        FuncType::new(&engine, [this, obj], []),
        |caller, params, _results| {
            Box::pin(async move {
                super::construct_into(caller, abi_arg(params, 0)?, abi_arg(params, 1)?).await
            })
        },
    )?;
    Ok(())
}

/// Build the class against this store's slot funcs and define its vtable
/// global. Runs after [`install`] registered the funcs on `linker`.
pub(crate) fn install_class(
    linker: &mut Linker<StoreData>,
    store: &mut Store<StoreData>,
    intr: &IntrinsicTypes,
    string_vtable: Val,
) -> wasmtime::Result<HostClass> {
    let universal = crate::runtime::prelude::vtable::set_universal_slots(store, intr);
    HostClass::install(
        linker,
        store,
        intr,
        string_vtable,
        HostClassSpec {
            key: &crate::mangle::prelude("Set"),
            internal_slots: &[SET_DATA],
            slots: &SLOTS,
            universal,
        },
    )
}

/// The four algebra methods, dispatched to their parent-module impls.
#[derive(Clone, Copy)]
enum AlgebraOp {
    Union,
    Intersection,
    Difference,
    SymmetricDifference,
}

impl AlgebraOp {
    async fn run(
        self,
        caller: &mut wasmtime::Caller<'_, StoreData>,
        recv: &Val,
        other: &Val,
    ) -> wasmtime::Result<Val> {
        match self {
            AlgebraOp::Union => super::union(caller, recv, other).await,
            AlgebraOp::Intersection => super::intersection(caller, recv, other).await,
            AlgebraOp::Difference => super::difference(caller, recv, other).await,
            AlgebraOp::SymmetricDifference => {
                super::symmetric_difference(caller, recv, other).await
            }
        }
    }
}

/// The three relation predicates, dispatched to their parent-module impls.
#[derive(Clone, Copy)]
enum RelationOp {
    SubsetOf,
    SupersetOf,
    DisjointFrom,
}

impl RelationOp {
    async fn run(
        self,
        caller: &mut wasmtime::Caller<'_, StoreData>,
        recv: &Val,
        other: &Val,
    ) -> wasmtime::Result<bool> {
        match self {
            RelationOp::SubsetOf => super::is_subset_of(caller, recv, other).await,
            RelationOp::SupersetOf => super::is_superset_of(caller, recv, other).await,
            RelationOp::DisjointFrom => super::is_disjoint_from(caller, recv, other).await,
        }
    }
}

fn method(params: Vec<crate::Param>, ret: Type, doc: &str) -> crate::MethodSig {
    crate::MethodSig {
        overloads: Vec::new(),
        optional: false,
        generics: Default::default(),
        params,
        ret,
        predicate: None,
        doc: crate::runtime::prelude::declaration::doc(doc),
        private_name: false,
        abstract_member: false,
        inherited_from: None,
        reads_this: false,
    }
}

/// A set-algebra method: generic over the other set's element type `U`.
fn algebra(ret: Type, doc: &str) -> crate::MethodSig {
    crate::MethodSig {
        generics: crate::GenericParameters::unconstrained(vec!["U".to_string()]),
        ..method(
            vec![crate::Param::new(
                "other",
                Type::Readonly(Box::new(Type::prelude_class(
                    "Set",
                    vec![Type::TypeVar("U".to_string())],
                ))),
            )],
            ret,
            doc,
        )
    }
}

/// The type surface this module implements: its slice of the prelude
/// declaration (see `declaration::prelude_package_declaration`).
#[allow(clippy::too_many_lines)]
pub(crate) fn declare_types(defs: &mut crate::PackageDeclaration) {
    use crate::runtime::prelude::declaration::doc;
    use crate::{FieldSig, Param, Span, TypeKind, TypeSymbol, Visibility};
    let t = || Type::TypeVar("T".to_string());
    let u = || Type::TypeVar("U".to_string());
    let set = |element: Type| Type::prelude_class("Set", vec![element]);
    let iterator = |element: Type| Type::prelude_interface("Iterator", vec![element]);
    let value_param = || Param::new("value", t());

    // `ReadonlySet` is `Set` seen through `readonly`: the typechecker rejects
    // the mutating methods, and the value is the same `Set` at runtime.
    defs.types.insert(
        "ReadonlySet".to_string(),
        TypeSymbol {
            name: "ReadonlySet".to_string(),
            mangled_name: crate::mangle::prelude("ReadonlySet"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Alias {
                generics: crate::GenericParameters::unconstrained(vec!["T".to_string()]),
                ty: Type::Readonly(Box::new(set(t()))),
                doc: doc("/** A `Set` that can only be read: `has`, `size`, `forEach`, iteration and the set algebra, but not `add`, `delete` or `clear`. Every `Set<T>` is a `ReadonlySet<T>`. */"),
            },
            type_only: false,
        },
    );
    let methods = BTreeMap::from([
        (
            "add".to_string(),
            method(
                vec![value_param()],
                set(t()),
                "/**\n * Adds `value` to the set. No-op if `value` is already present (compared by structural equality).\n * @returns The same set (for chaining).\n */",
            ),
        ),
        (
            "has".to_string(),
            method(
                vec![value_param()],
                Type::Boolean,
                "/**\n * Returns `true` when `value` is present.\n * @param value The value to test for.\n */",
            ),
        ),
        (
            "delete".to_string(),
            method(
                vec![value_param()],
                Type::Boolean,
                "/**\n * Removes `value` from the set. Returns `true` when something was actually removed.\n * @param value The value to remove.\n */",
            ),
        ),
        (
            "values".to_string(),
            method(
                Vec::new(),
                iterator(t()),
                "/** Returns a lazy `Iterator<T>` over the elements in insertion order. It walks the set live: elements added later are visited, elements deleted first are skipped. */",
            ),
        ),
        (
            // A live cursor over `T`; makes `Set<T>` structurally satisfy
            // `Iterable<T>`.
            "iterator".to_string(),
            method(
                Vec::new(),
                iterator(t()),
                "/** Returns a fresh `Iterator<T>` over the elements in insertion order. It walks the set live: elements added later are visited, elements deleted first are skipped. */",
            ),
        ),
        (
            "clear".to_string(),
            method(Vec::new(), Type::Void, "/** Removes every element. */"),
        ),
        (
            "keys".to_string(),
            method(
                Vec::new(),
                iterator(t()),
                "/** Alias of `values()` — sets have no separate keys. */",
            ),
        ),
        (
            "entries".to_string(),
            method(
                Vec::new(),
                iterator(Type::Tuple(vec![t(), t()].into())),
                "/** Returns a lazy `Iterator<[T, T]>` of `[value, value]` pairs (the element repeats, mirroring `Map#entries`). */",
            ),
        ),
        (
            "forEach".to_string(),
            method(
                vec![Param::new(
                    "callback",
                    Type::Function {
                        generics: Default::default(),
                        optional: 0,
                        params: vec![t(), t(), set(t())],
                        ret: Box::new(Type::Void),
                        predicate: None,
                        has_rest: false,
                    },
                )],
                Type::Void,
                "/**\n * Calls `callback(value, value, set)` once for each element in insertion order, including elements the callback adds.\n * @param callback Function called once per element, which JS passes as both value and key.\n */",
            ),
        ),
        (
            "union".to_string(),
            algebra(
                set(Type::union(vec![t(), u()])),
                "/**\n * Returns a new set with every element of this set and `other`.\n * Neither input is modified; first-seen order is kept.\n */",
            ),
        ),
        (
            "intersection".to_string(),
            algebra(
                set(Type::intersection(vec![t(), u()])),
                "/**\n * Returns a new set with the elements present in both this set and `other`.\n * Neither input is modified.\n */",
            ),
        ),
        (
            "difference".to_string(),
            algebra(
                set(t()),
                "/**\n * Returns a new set with this set's elements that are not in `other`.\n * Neither input is modified.\n */",
            ),
        ),
        (
            "symmetricDifference".to_string(),
            algebra(
                set(Type::union(vec![t(), u()])),
                "/**\n * Returns a new set with the elements in exactly one of this set and `other` (the overlap is dropped).\n * Neither input is modified.\n */",
            ),
        ),
        (
            "isSubsetOf".to_string(),
            algebra(
                Type::Boolean,
                "/** Returns `true` when every element of this set is in `other`. */",
            ),
        ),
        (
            "isSupersetOf".to_string(),
            algebra(
                Type::Boolean,
                "/** Returns `true` when every element of `other` is in this set. */",
            ),
        ),
        (
            "isDisjointFrom".to_string(),
            algebra(
                Type::Boolean,
                "/** Returns `true` when this set and `other` share no elements. */",
            ),
        ),
    ]);
    let values_param = Param::with_default(
        "values",
        Type::union(vec![
            Type::Readonly(Box::new(Type::Array(Box::new(t())))),
            Type::prelude_interface("Iterable", vec![t()]),
            Type::prelude_interface("Iterator", vec![t()]),
            Type::Null,
            Type::Undefined,
        ]),
        crate::DefaultValue::Undefined,
    );
    defs.types.insert(
        "Set".to_string(),
        TypeSymbol {
            name: "Set".to_string(),
            mangled_name: crate::mangle::prelude("Set"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Class {
                abstract_class: false,
                generics: crate::GenericParameters {
                    names: vec!["T".to_string()],
                    constraints: Box::new(BTreeMap::new()),
                    defaults: Box::new(BTreeMap::from([("T".to_string(), Type::Unknown)])),
                },
                fields: BTreeMap::from([
                    (
                        SET_DATA.to_string(),
                        FieldSig {
                            ty: Type::Unknown,
                            visibility: Visibility::Private,
                            readonly: true,
                            optional: false,
                            method: false,
                            over_prototype: false,
                            abstract_property: false,
                            doc: None,
                            private_name: false,
                            inherited_from: None,
                        },
                    ),
                    (
                        "size".to_string(),
                        FieldSig {
                            ty: Type::Number,
                            visibility: Visibility::Public,
                            readonly: true,
                            optional: false,
                            method: false,
                            over_prototype: false,
                            abstract_property: false,
                            doc: doc("/** The number of elements currently in the set. */"),
                            private_name: false,
                            inherited_from: None,
                        },
                    ),
                ]),
                narrowing_checks: BTreeMap::new(),
                methods,
                method_visibility: BTreeMap::new(),
                accessors: vec![crate::AccessorSig::Getter {
                    name: "size".to_string(),
                    ret_ty: Type::Number,
                    private_name: false,
                    abstract_member: false,
                }],
                constructor: vec![values_param],
                constructor_visibility: Visibility::Public,
                statics: BTreeMap::new(),
                static_visibility: BTreeMap::new(),
                static_fields: BTreeMap::new(),
                static_accessors: Vec::new(),
                extends: None,
                implements: Vec::new(),
                doc: doc(
                    "/** A hash-backed unique-value collection. Elements are compared by structural equality through each element's `equals` method; lookup buckets via `hash`. Iteration follows insertion order. Construct one with `new Set<T>()`, optionally from values: `new Set([1, 2, 2])` dedups to size 2. */",
                ),
            },
            type_only: false,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host's slot table follows the declaration the guest lays out the
    /// vtable from: every method and getter, sorted by name, each with its
    /// arity, whether it is generic, and a `boolean` result where it returns one.
    #[test]
    fn slots_follow_the_declaration() {
        let mut defs = crate::PackageDeclaration::with_package(MODULE_NAME);
        declare_types(&mut defs);
        crate::runtime::host_class::assert_slots_follow(&defs.types["Set"].kind, &SLOTS);
    }
}
