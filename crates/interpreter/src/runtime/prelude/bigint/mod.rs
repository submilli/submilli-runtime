//! The Rust port of the prelude's `BigInt` instance-method surface
//! (`toString(radix?)`, `toJson`). The arbitrary-precision compute lives in
//! [`crate::runtime::prelude::bigint::ops`] (num-bigint); this module is the wasmtime boundary
//! that reads the `$bigint` receiver and marshals the `$string` result.
//!
//! The arithmetic/conversion operators stay under `submilli:bigint` — the live
//! Wasm prelude still imports them — exactly as Number's low-level conversions
//! stay under `submilli:number`. They re-home when the prelude is fully ported.

use crate::runtime::host::{abi_arg, abi_result};
pub(crate) mod ops;

use wasmtime::{Caller, FuncType, HeapType, Linker, RefType, Val, ValType};

use crate::runtime::StoreData;
use crate::runtime::host::{
    intrinsic_bigint_type, intrinsic_string_type, register_host_fn, write_submilli_string_struct,
};
use crate::runtime::intrinsic_types::intrinsic_types;
use crate::runtime::prelude::bigint::ops::{limbs_to_bigint, read_bigint_struct};
use crate::runtime::prelude::{MODULE_NAME, declare_method};
use crate::{MangledName, PackageDeclaration, Param, Type};

/// Dispatch key for an instance method `BigInt#<m>` — the prelude's `BigInt`
/// interface mangled name extended by the method.
fn method_key(method: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("BigInt"), method)
}

pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let bigint_ref = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intrinsic_bigint_type(&engine)?),
    ));
    let string_ref = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intrinsic_string_type(&engine)?),
    ));

    // `BigInt#toString(radix)` — radix defaults to 10 (supplied by codegen from
    // the interface default); out of `[2, 36]` throws a `RangeError`.
    let s = string_ref.clone();
    register_host_fn(
        linker,
        MODULE_NAME,
        method_key("toString"),
        FuncType::new(&engine, [bigint_ref.clone(), ValType::F64], [s]),
        |caller, params, results| {
            let (sign, limbs) = read_bigint_struct(caller, abi_arg(params, 0)?, "BigInt#toString")?;
            let radix = match *abi_arg(params, 1)? {
                Val::F64(bits) => f64::from_bits(bits),
                ref other => wasmtime::bail!("BigInt#toString expects f64 radix, got {other:?}"),
            };
            let truncated = radix.trunc();
            if radix.is_nan() || !(2.0..=36.0).contains(&truncated) {
                wasmtime::bail!("toString radix must be between 2 and 36");
            }
            let text =
                ops::format_bigint(caller, &limbs_to_bigint(sign, &limbs)?, truncated as u32)?;
            *abi_result(results, 0)? = string_val(caller, &text)?;
            Ok(())
        },
    )?;

    // `BigInt#toJson` — canonical decimal; JSON has no native bigint literal, so
    // it matches `toString()`.
    register_host_fn(
        linker,
        MODULE_NAME,
        method_key("toJson"),
        FuncType::new(&engine, [bigint_ref.clone()], [string_ref]),
        |caller, params, results| {
            let (sign, limbs) = read_bigint_struct(caller, abi_arg(params, 0)?, "BigInt#toJson")?;
            let text = ops::format_bigint(caller, &limbs_to_bigint(sign, &limbs)?, 10)?;
            *abi_result(results, 0)? = string_val(caller, &text)?;
            Ok(())
        },
    )?;

    // `BigInt(value: string | number)` — the conversion call-signature
    // (`Dispatch::Static`, only the boxed value arrives).
    // Non-null: the declared `string | number` union has no null member, so
    // codegen's import lowers to `(ref $Object)`.
    let obj_param = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(
            crate::runtime::intrinsic_types::build_intrinsic_types(&engine)?.object,
        ),
    ));
    register_host_fn(
        linker,
        MODULE_NAME,
        crate::mangle::call_signature(&crate::mangle::prelude("BigIntConstructor")),
        FuncType::new(&engine, [obj_param], [bigint_ref]),
        |caller, params, results| {
            *abi_result(results, 0)? = bigint_ctor_call(caller, abi_arg(params, 0)?)?;
            Ok(())
        },
    )?;

    Ok(())
}

/// `BigInt(value)`: a `$string` parses as a decimal literal (trimmed; invalid
/// text throws); a `$boxed_number` must be a finite integer (matching JS
/// `BigInt(n)`), converted exactly for safe-range integers. A string may be a
/// `$string` subtype, such as a key `Object.keys` returns.
fn bigint_ctor_call(caller: &mut Caller<'_, StoreData>, value: &Val) -> wasmtime::Result<Val> {
    let Val::AnyRef(Some(any)) = value else {
        return Err(crate::runtime::host::type_error(
            "BigInt(value): value is null",
        ));
    };
    let intr = intrinsic_types(&mut *caller)?;
    let Some(st) = any.as_struct(&mut *caller)? else {
        return Err(crate::runtime::host::type_error(
            "BigInt(value): not a struct value",
        ));
    };
    if st.matches_ty(&*caller, &intr.string)? {
        let s = crate::runtime::host::read_string_arg(caller, value, "BigInt(string)")?;
        let parsed = ops::parse_decimal(caller, &s, "BigInt(string)")?;
        return crate::runtime::prelude::bigint::ops::make_bigint_struct(caller, parsed);
    }
    if wasmtime::StructType::eq(&st.ty(&*caller)?, &intr.boxed_number) {
        let n = match st.field(&mut *caller, 1)? {
            Val::F64(bits) => f64::from_bits(bits),
            other => wasmtime::bail!("BigInt(number): field 1 is {other:?}, not f64"),
        };
        let parsed = ops::integer_number(n, "BigInt(number)")?;
        return ops::make_bigint_struct(caller, parsed);
    }
    Err(crate::runtime::host::type_error(
        "BigInt(value): expected a string or number",
    ))
}

pub fn declare(defs: &mut PackageDeclaration) {
    // First param is the (implicit) `$bigint` receiver.
    declare_method(
        defs,
        "toString",
        method_key("toString"),
        vec![
            Param::new("value", Type::BigInt),
            Param::new("radix", Type::Number),
        ],
        Type::String,
    );
    declare_method(
        defs,
        "toJson",
        method_key("toJson"),
        vec![Param::new("value", Type::BigInt)],
        Type::String,
    );
    declare_method(
        defs,
        "BigInt",
        crate::mangle::call_signature(&crate::mangle::prelude("BigIntConstructor")),
        vec![Param::new(
            "value",
            Type::Union(vec![Type::String, Type::Number]),
        )],
        Type::BigInt,
    );
}

fn string_val(caller: &mut Caller<'_, StoreData>, s: &str) -> wasmtime::Result<Val> {
    let st = write_submilli_string_struct(caller, s)?;
    Ok(Val::AnyRef(Some(st.to_anyref())))
}

/// The type/interface surface this module implements — its slice of the
/// prelude declaration (see `declaration::prelude_package_declaration`).
#[allow(clippy::too_many_lines)]
pub(crate) fn declare_types(defs: &mut crate::PackageDeclaration) {
    use crate::runtime::prelude::declaration::doc;
    use crate::{
        Dispatch, MethodSig, Param, Span, Type, TypeKind, TypeSymbol, ValueKind, ValueSymbol,
    };
    use std::collections::BTreeMap;
    defs.types.insert(
        "BigInt".to_string(),
        TypeSymbol {
            name: "BigInt".to_string(),
            mangled_name: crate::mangle::prelude("BigInt"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Interface { extends: Vec::new(), index: None, more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::from([
                    ("valueOf".to_string(), crate::runtime::prelude::value_of::signature(Type::BigInt)),
                    (
                        "toString".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::with_default(
                                "radix",
                                Type::Number,
                                crate::DefaultValue::Number(10.0),
                            )],
                            ret: Type::String,
                            predicate: None,
                            doc: doc(
                                "/**\n * Returns this bigint formatted in the given base.\n * @param radix Base 2–36 (out of range throws a `RangeError`). Defaults to `10`.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "toJson".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: Vec::new(),
                            ret: Type::String,
                            predicate: None,
                            doc: doc(
                                "/** Returns the canonical decimal representation — JSON has no native bigint literal, so this matches `toString`. A future strict mode may quote the result. */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                ]),
                properties: BTreeMap::new(),
                call: None,
                construct: None,
                dispatch: Dispatch::Direct,
                doc: doc(
                    "/** Arbitrary-precision integer. Literals use the `n` suffix: `42n`. */",
                ),
            },
            type_only: false,
        },
    );
    defs.types.insert(
        "BigIntConstructor".to_string(),
        TypeSymbol {
            name: "BigIntConstructor".to_string(),
            mangled_name: crate::mangle::prelude("BigIntConstructor"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Interface { extends: Vec::new(), index: None, more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::from([
                    (
                        "fromString".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::new("value", Type::String)],
                            ret: Type::BigInt,
                            predicate: None,
                            doc: doc(
                                "/** Parse a decimal string as a bigint. Throws `Error` on a malformed string. */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                ]),
                properties: BTreeMap::new(),
                call: Some(MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::new(
                                "value",
                                Type::Union(vec![Type::String, Type::Number]),
                            )],
                            ret: Type::BigInt,
                            predicate: None,
                            doc: doc(
                                "/**\n * Convert a `string` or `number` to a `bigint`.\n * - String input is parsed as a decimal of arbitrary length. Throws `Error` on a malformed string.\n * - Number input must be a finite integer. Throws on NaN, ±Inf, or non-integer values.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        }),
                construct: None,
                dispatch: Dispatch::Static,
                doc: doc(
                    "/** Constructor object for `bigint`. Accessed via the global `BigInt` binding. */",
                ),
            },
            type_only: false,
        },
    );
    defs.values.insert(
        "BigInt".to_string(),
        ValueSymbol {
            name: "BigInt".to_string(),
            mangled_name: crate::mangle::prelude("BigInt"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: Type::prelude_interface("BigIntConstructor".to_string(), Vec::new()),
                doc: doc(
                    "/** The `BigInt` constructor — call `BigInt(n)` to convert an integer-valued number to a bigint. Use `BigInt.fromString(s)` for string parsing. */",
                ),
            },
            type_only: false,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RuntimeConfig, Vfs, install_runtime_async};
    use wasmtime::Func;

    #[tokio::test]
    async fn boxed_and_raw_numbers_convert_exactly_at_full_double_range() {
        let config = RuntimeConfig::default();
        let engine = config.engine().unwrap();
        let mut store = config
            .store_async(&engine, StoreData::with_vfs("test-run".into(), Vfs::none()))
            .unwrap();
        let mut linker = Linker::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .unwrap();
        let callback = Func::new(
            &mut store,
            FuncType::new(&engine, [], []),
            |mut caller, _, _| {
                for (number, expected) in [
                    (0.0, num_bigint::BigInt::from(0)),
                    (-0.0, num_bigint::BigInt::from(0)),
                    (
                        9007199254740992.0,
                        num_bigint::BigInt::from(1u64) << 53usize,
                    ),
                    (2f64.powi(127), num_bigint::BigInt::from(1u64) << 127usize),
                    (
                        -2f64.powi(128),
                        -(num_bigint::BigInt::from(1u64) << 128usize),
                    ),
                    (
                        f64::MAX,
                        (num_bigint::BigInt::from(1u64) << 1024usize)
                            - (num_bigint::BigInt::from(1u64) << 971usize),
                    ),
                ] {
                    assert_eq!(ops::integer_number(number, "test")?, expected);
                    let boxed =
                        crate::runtime::host::write_boxed_number_struct(&mut caller, number)?;
                    let converted =
                        bigint_ctor_call(&mut caller, &Val::AnyRef(Some(boxed.to_anyref())))?;
                    let (sign, limbs) = read_bigint_struct(&mut caller, &converted, "test")?;
                    assert_eq!(limbs_to_bigint(sign, &limbs)?, expected);
                    assert!(limbs.len() <= 16);
                }
                for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1.5, -1.5] {
                    let error = ops::integer_number(number, "test").unwrap_err();
                    assert!(format!("{error}").contains("cannot convert"));
                }
                Ok(())
            },
        );
        store.set_fuel(100000).unwrap();
        callback.call_async(&mut store, &[], &mut []).await.unwrap();
    }
}
