//! ABI wiring for the `Map` class: the class declaration, the host fns behind
//! its vtable slots, constructor and static, and the store-bound class itself
//! (vtable, field names, closures; see [`crate::runtime::host_class`]). The
//! operations live in the parent module.

use crate::runtime::host::{abi_arg, abi_result};
use wasmtime::{FuncType, HeapType, Linker, RefType, Store, Val, ValType};

use crate::runtime::StoreData;
use crate::runtime::host::{register_host_fn, register_host_fn_async};
use crate::runtime::host_class::{self, ACCEPTS_UNDEFINED, HostClass, HostClassSpec, SlotDecl};
use crate::runtime::intrinsic_types::{IntrinsicTypes, build_intrinsic_types};
use crate::runtime::prelude::{MODULE_NAME, closure};
use crate::{MangledName, Type};
use std::collections::BTreeMap;

/// The internal slot holding the map's state: JavaScript's `[[MapData]]`.
/// Not an identifier, so no subclass field can collide with it.
const MAP_DATA: &str = "[[MapData]]";

/// The vtable slots, in vtable order.
const SLOTS: [SlotDecl; 11] = [
    SlotDecl::new("clear", 0),
    SlotDecl::new("delete", 1)
        .with_parameters(ACCEPTS_UNDEFINED)
        .returns_boolean(),
    SlotDecl::new("entries", 0),
    SlotDecl::new("forEach", 1),
    SlotDecl::new("get", 1).with_parameters(ACCEPTS_UNDEFINED),
    SlotDecl::new("get size", 0),
    SlotDecl::new("has", 1)
        .with_parameters(ACCEPTS_UNDEFINED)
        .returns_boolean(),
    SlotDecl::new("iterator", 0),
    SlotDecl::new("keys", 0),
    SlotDecl::new("set", 2).with_parameters(r#"[{"u":true},{"u":true}]"#),
    SlotDecl::new("values", 0),
];

/// `set`'s vtable field: the subclass constructor adds entries through it.
pub(super) const SET_VTABLE_FIELD: usize = match host_class::vtable_field(&SLOTS, "set") {
    Some(field) => field,
    // Evaluated at build time: a missing slot fails the build.
    None => panic!("`Map` declares a `set` slot"),
};

/// The dispatch key of `Map#<member>`.
fn key(member: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("Map"), member)
}

/// The `$Map` instance type, as the guest reconstructs it.
pub(crate) fn instance_type(
    engine: &wasmtime::Engine,
    intr: &IntrinsicTypes,
) -> wasmtime::Result<wasmtime::StructType> {
    host_class::instance_type(engine, intr, &SLOTS)
}

pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = build_intrinsic_types(&engine)?;
    let obj = ValType::Ref(RefType::new(
        true,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    let this = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    let map = ValType::Ref(RefType::new(false, instance_type(&engine, &intr)?.into()));
    let ty = |name: &str| host_class::slot_type(&engine, &intr, &SLOTS, name);

    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("get"),
        ty("get")?,
        |caller, params, results| {
            Box::pin(async move {
                *abi_result(results, 0)? =
                    super::get(caller, abi_arg(params, 0)?, abi_arg(params, 1)?).await?;
                Ok(())
            })
        },
    )?;
    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("set"),
        ty("set")?,
        |caller, params, results| {
            Box::pin(async move {
                *abi_result(results, 0)? = super::set(
                    caller,
                    abi_arg(params, 0)?,
                    abi_arg(params, 1)?,
                    abi_arg(params, 2)?,
                )
                .await?;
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
                    closure::read_callback(caller, abi_arg(params, 1)?, "Map#forEach callback")?;
                super::for_each(caller, abi_arg(params, 0)?, &f).await?;
                *abi_result(results, 0)? = crate::runtime::prelude::undefined::value(caller)?;
                Ok(())
            })
        },
    )?;
    register_host_fn(
        linker,
        MODULE_NAME,
        key("keys"),
        ty("keys")?,
        |caller, params, results| {
            *abi_result(results, 0)? = super::keys(caller, abi_arg(params, 0)?)?;
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        MODULE_NAME,
        key("values"),
        ty("values")?,
        |caller, params, results| {
            *abi_result(results, 0)? = super::values(caller, abi_arg(params, 0)?)?;
            Ok(())
        },
    )?;
    for name in ["entries", "iterator"] {
        register_host_fn(
            linker,
            MODULE_NAME,
            key(name),
            ty(name)?,
            |caller, params, results| {
                *abi_result(results, 0)? = super::entries(caller, abi_arg(params, 0)?)?;
                Ok(())
            },
        )?;
    }
    // `new Map(entries?)`. A host constructor gets its declared default at the
    // call, so `entries` is `undefined` when omitted.
    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("constructor"),
        FuncType::new(&engine, [obj.clone()], [map.clone()]),
        |caller, params, results| {
            Box::pin(async move {
                *abi_result(results, 0)? = super::construct(caller, abi_arg(params, 0)?).await?;
                Ok(())
            })
        },
    )?;
    // `super(entries?)` of a subclass, on the instance its constructor made.
    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("constructor_init"),
        FuncType::new(&engine, [this.clone(), obj.clone()], []),
        |caller, params, _results| {
            Box::pin(async move {
                super::construct_into(caller, abi_arg(params, 0)?, abi_arg(params, 1)?).await
            })
        },
    )?;
    let (_, key_selector) =
        crate::runtime::prelude::iterator::value_closure_type(&engine, &intr, 2)?;
    register_host_fn_async(
        linker,
        MODULE_NAME,
        crate::mangle::static_member(&crate::mangle::prelude("Map"), "groupBy"),
        FuncType::new(
            &engine,
            [obj, ValType::Ref(RefType::new(false, key_selector.into()))],
            [map],
        ),
        |caller, params, results| {
            Box::pin(async move {
                *abi_result(results, 0)? = crate::runtime::prelude::object::map_group_by(
                    caller,
                    abi_arg(params, 0)?,
                    abi_arg(params, 1)?,
                )
                .await?;
                Ok(())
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
    let universal = crate::runtime::prelude::vtable::map_universal_slots(store, intr);
    HostClass::install(
        linker,
        store,
        intr,
        string_vtable,
        HostClassSpec {
            key: &crate::mangle::prelude("Map"),
            internal_slots: &[MAP_DATA],
            slots: &SLOTS,
            universal,
        },
    )
}

/// `Map.groupBy`'s parameters, as tsc's lib declares them.
fn group_by_params() -> Vec<crate::Param> {
    let element = Type::TypeVar("T".into());
    vec![
        crate::Param::new(
            "items",
            Type::union(vec![
                Type::Readonly(Box::new(Type::Array(Box::new(element.clone())))),
                Type::prelude_interface("Iterable", vec![element.clone()]),
                Type::prelude_interface("Iterator", vec![element.clone()]),
            ]),
        ),
        crate::Param::new(
            "keySelector",
            Type::Function {
                generics: Default::default(),
                params: vec![element, Type::Number],
                optional: 0,
                ret: Box::new(Type::TypeVar("K".into())),
                predicate: None,
                has_rest: false,
            },
        ),
    ]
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

/// The type surface this module implements: its slice of the prelude
/// declaration (see `declaration::prelude_package_declaration`).
#[allow(clippy::too_many_lines)]
pub(crate) fn declare_types(defs: &mut crate::PackageDeclaration) {
    use crate::runtime::prelude::declaration::doc;
    use crate::{FieldSig, Param, Span, TypeKind, TypeSymbol, Visibility};
    let k = || Type::TypeVar("K".to_string());
    let v = || Type::TypeVar("V".to_string());
    let map = || Type::prelude_class("Map", vec![k(), v()]);
    let entry = || Type::Tuple(vec![k(), v()].into());
    let iterator = |t: Type| Type::prelude_interface("Iterator", vec![t]);
    let key_param = || Param::new("key", k());

    // `ReadonlyMap` is `Map` seen through `readonly`: the typechecker rejects
    // the mutating methods, and the value is the same `Map` at runtime.
    defs.types.insert(
        "ReadonlyMap".to_string(),
        TypeSymbol {
            name: "ReadonlyMap".to_string(),
            mangled_name: crate::mangle::prelude("ReadonlyMap"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Alias {
                generics: crate::GenericParameters::unconstrained(vec!["K".to_string(), "V".to_string()]),
                ty: Type::Readonly(Box::new(map())),
                doc: doc("/** A `Map` that can only be read: `get`, `has`, `size`, `forEach` and iteration, but not `set`, `delete` or `clear`. Every `Map<K, V>` is a `ReadonlyMap<K, V>`. */"),
            },
            type_only: false,
        },
    );
    let methods = BTreeMap::from([
        (
            "get".to_string(),
            method(
                vec![key_param()],
                Type::Union(vec![v(), Type::Undefined]),
                "/**\n * Returns the value associated with `key`, or `undefined` if the key is not present.\n * @param key The key to look up.\n */",
            ),
        ),
        (
            "set".to_string(),
            method(
                vec![key_param(), Param::new("value", v())],
                map(),
                "/**\n * Associates `value` with `key`, overwriting any prior value.\n * @returns The same map (for chaining).\n */",
            ),
        ),
        (
            "has".to_string(),
            method(
                vec![key_param()],
                Type::Boolean,
                "/**\n * Returns `true` when `key` is present.\n * @param key The key to test for.\n */",
            ),
        ),
        (
            "delete".to_string(),
            method(
                vec![key_param()],
                Type::Boolean,
                "/**\n * Removes `key` from the map. Returns `true` when something was actually removed.\n * @param key The key to remove.\n */",
            ),
        ),
        (
            "keys".to_string(),
            method(
                Vec::new(),
                iterator(k()),
                "/** Returns a lazy `Iterator<K>` over the keys in insertion order. It walks the map live: keys added later are visited, keys deleted first are skipped. */",
            ),
        ),
        (
            "values".to_string(),
            method(
                Vec::new(),
                iterator(v()),
                "/** Returns a lazy `Iterator<V>` over the values in insertion order. It walks the map live: entries added later are visited, entries deleted first are skipped. */",
            ),
        ),
        (
            "entries".to_string(),
            method(
                Vec::new(),
                iterator(entry()),
                "/** Returns a lazy `Iterator<[K, V]>` over the entries — the same cursor `for-of` uses. */",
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
                        params: vec![v(), k(), map()],
                        ret: Box::new(Type::Void),
                        predicate: None,
                        has_rest: false,
                    },
                )],
                Type::Void,
                "/**\n * Calls `callback(value, key, map)` once for each entry in insertion order, including entries the callback adds.\n * @param callback Function called once per entry — value first, key second, matching JS.\n */",
            ),
        ),
        (
            // A live cursor over `[K, V]` pairs; this is what makes
            // `Map<K, V>` structurally satisfy `Iterable<[K, V]>`.
            "iterator".to_string(),
            method(
                Vec::new(),
                iterator(entry()),
                "/** Returns a fresh `Iterator<[K, V]>` over the entries in insertion order. It walks the map live: entries added later are visited, entries deleted first are skipped. */",
            ),
        ),
        (
            "clear".to_string(),
            method(Vec::new(), Type::Void, "/** Removes every entry. */"),
        ),
    ]);
    let entries_param = Param::with_default(
        "entries",
        Type::union(vec![
            Type::Readonly(Box::new(Type::Array(Box::new(Type::Readonly(Box::new(
                entry(),
            )))))),
            Type::prelude_interface("Iterable", vec![entry()]),
            Type::prelude_interface("Iterator", vec![entry()]),
            Type::Null,
            Type::Undefined,
        ]),
        crate::DefaultValue::Undefined,
    );
    let group_by = crate::MethodSig {
        overloads: Vec::new(),
        optional: false,
        generics: crate::GenericParameters::unconstrained(vec!["K".to_string(), "T".to_string()]),
        params: group_by_params(),
        ret: Type::prelude_class(
            "Map",
            vec![
                Type::TypeVar("K".to_string()),
                Type::Array(Box::new(Type::TypeVar("T".to_string()))),
            ],
        ),
        predicate: None,
        doc: doc(
            "/** Groups iterable elements by the callback's result: a `Map` from each key to the elements it was returned for, in first-seen order. The callback receives the element and its index. */",
        ),
        private_name: false,
        abstract_member: false,
        inherited_from: None,
        reads_this: false,
    };
    defs.types.insert(
        "Map".to_string(),
        TypeSymbol {
            name: "Map".to_string(),
            mangled_name: crate::mangle::prelude("Map"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Class {
                abstract_class: false,
                generics: crate::GenericParameters {
                    names: vec!["K".to_string(), "V".to_string()],
                    constraints: Box::new(BTreeMap::new()),
                    defaults: Box::new(BTreeMap::from([
                        ("K".to_string(), Type::Unknown),
                        ("V".to_string(), Type::Unknown),
                    ])),
                },
                fields: BTreeMap::from([
                    (
                        MAP_DATA.to_string(),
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
                            doc: doc("/** The number of entries currently in the map. */"),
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
                constructor: vec![entries_param],
                constructor_visibility: Visibility::Public,
                statics: BTreeMap::from([("groupBy".to_string(), group_by)]),
                static_visibility: BTreeMap::new(),
                static_fields: BTreeMap::new(),
                static_accessors: Vec::new(),
                extends: None,
                implements: Vec::new(),
                doc: doc(
                    "/** A hash-backed key-value collection. Keys are compared by structural equality through each key's `equals` method; lookup buckets via `hash`. Iteration follows insertion order. Construct one with `new Map<K, V>()`, optionally from `[K, V]` entries: `new Map([[\"a\", 1]])`. */",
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
    /// arity, and a `boolean` result where the method returns one.
    #[test]
    fn slots_follow_the_declaration() {
        let mut defs = crate::PackageDeclaration::with_package(MODULE_NAME);
        declare_types(&mut defs);
        crate::runtime::host_class::assert_slots_follow(&defs.types["Map"].kind, &SLOTS);
    }
}
