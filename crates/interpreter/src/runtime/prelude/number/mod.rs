//! The Rust port of the prelude's `Number` / `NumberConstructor` surface.
//!
//! The compute lives in [`crate::runtime::number`] (Ryū-backed formatting,
//! Eisel-Lemire parsing); this module is the wasmtime boundary that marshals
//! `f64` ↔ `$string` across it and registers each method under its dispatch key.

use crate::runtime::host::{abi_arg, abi_result};
use wasmtime::{
    Caller, FuncType, Global, GlobalType, HeapType, Linker, Mutability, RefType, Store, Val,
    ValType,
};

use crate::runtime::StoreData;
use crate::runtime::host::{
    intrinsic_string_type, read_string_arg, register_host_fn, write_submilli_string_struct,
};
use crate::runtime::intrinsic_types::intrinsic_types;
use crate::runtime::number::{
    format_number_js, parse_float_js, parse_int_with_radix, to_exponential_js, to_fixed_js,
    to_precision_js, to_string_radix_js,
};
use crate::runtime::prelude::{MODULE_NAME, declare_method};
use crate::{MangledName, PackageDeclaration, Param, Span, Type, ValueKind, ValueSymbol};

/// `2^53 - 1`, the largest integer an `f64` can represent without losing
/// neighbours — the `isSafeInteger` bound.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The `NumberConstructor` static constants — `Number.EPSILON`, … — as
/// `(field-name suffix, value)`. `MIN_VALUE` is the smallest positive
/// *subnormal* (`5e-324`), not `f64::MIN_POSITIVE`.
const NUMBER_CONSTANTS: [(&str, f64); 8] = [
    ("EPSILON", f64::EPSILON),
    ("MAX_VALUE", f64::MAX),
    ("MIN_VALUE", 5e-324),
    ("MAX_SAFE_INTEGER", MAX_SAFE_INTEGER),
    ("MIN_SAFE_INTEGER", -MAX_SAFE_INTEGER),
    ("POSITIVE_INFINITY", f64::INFINITY),
    ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
    ("NaN", f64::NAN),
];

/// The `globalThis` f64 constants — `NaN` / `Infinity` — keyed by their bare
/// prelude name (not the `NumberConstructor#` prefix the statics use).
const GLOBAL_CONSTANTS: [(&str, f64); 2] = [("NaN", f64::NAN), ("Infinity", f64::INFINITY)];

/// `Number(value)`: a boxed `number` is returned as it is; a `$string` parses
/// with JS `Number(...)` semantics; a `$bigint` converts to f64 (∞ on
/// overflow); a boxed boolean is 1 or 0; `undefined` is `NaN`. A string may be
/// a `$string` subtype, such as a key `Object.keys` returns. Anything else mirrors the Wasm wrapper's
/// failed cast as a catchable error.
fn number_ctor_call(caller: &mut Caller<'_, StoreData>, value: &Val) -> wasmtime::Result<f64> {
    if super::undefined::is_undefined(caller, value)? {
        return Ok(f64::NAN);
    }
    let Val::AnyRef(Some(any)) = value else {
        return Err(crate::runtime::host::type_error(
            "Number(value): value is null",
        ));
    };
    let intr = intrinsic_types(&mut *caller)?;
    let Some(st) = any.as_struct(&mut *caller)? else {
        return Err(crate::runtime::host::type_error(
            "Number(value): not a struct value",
        ));
    };
    if wasmtime::StructType::eq(&st.ty(&*caller)?, &intr.boxed_number) {
        let Val::F64(bits) = st.field(&mut *caller, 1)? else {
            return Err(crate::runtime::host::fatal_host_error(
                "Number(value): boxed number payload is not an f64",
            ));
        };
        return Ok(f64::from_bits(bits));
    }
    if wasmtime::StructType::eq(&st.ty(&*caller)?, &intr.boxed_boolean) {
        let Val::I32(value) = st.field(&mut *caller, 1)? else {
            return Err(crate::runtime::host::fatal_host_error(
                "Number(value): boxed boolean payload is not an i32",
            ));
        };
        return Ok(f64::from(value != 0));
    }
    if st.matches_ty(&*caller, &intr.string)? {
        let s = read_string_arg(caller, value, "Number(string)")?;
        return Ok(crate::runtime::number::string_to_number_js(&s));
    }
    if wasmtime::StructType::eq(&st.ty(&*caller)?, &intr.bigint) {
        use num_traits::ToPrimitive;
        let (sign, limbs) = crate::runtime::prelude::bigint::ops::read_bigint_struct(
            caller,
            value,
            "Number(bigint)",
        )?;
        return Ok(
            crate::runtime::prelude::bigint::ops::limbs_to_bigint(sign, &limbs)?
                .to_f64()
                .unwrap_or(f64::INFINITY),
        );
    }
    Err(crate::runtime::host::type_error(
        "Number(value): expected a number, boolean, string, bigint, or undefined",
    ))
}

/// `Number(value)`'s parameter. `null` and objects stay out: their
/// JavaScript conversions surprise (`Number(null)` and `Number([])` are 0).
/// An omitted argument is 0 and an explicit `undefined` is `NaN`, as in
/// JavaScript.
fn call_value() -> Param {
    Param::with_default(
        "value",
        Type::Union(vec![
            Type::Number,
            Type::Boolean,
            Type::String,
            Type::BigInt,
            Type::Undefined,
        ]),
        crate::DefaultValue::OmittedNumber {
            omitted: 0.0,
            undefined: f64::NAN,
        },
    )
}

/// The mangled name of a `globalThis` symbol (`isNaN`, `NaN`, …).
fn global_key(name: &str) -> MangledName {
    crate::mangle::prelude(name)
}

type FormatOp = fn(f64, f64) -> Result<String, String>;

/// Dispatch key for an instance method `Number#<m>` — the prelude's `Number`
/// interface mangled name extended by the method.
fn method_key(method: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("Number"), method)
}

/// Dispatch key for a `NumberConstructor` static (`Number.parseInt`, …).
fn ctor_key(method: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("NumberConstructor"), method)
}

pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let string_struct = intrinsic_string_type(&engine)?;
    let string_ref = ValType::Ref(RefType::new(false, HeapType::ConcreteStruct(string_struct)));

    // Instance formatters — receiver `f64` plus a digits/radix `f64` whose NaN /
    // default value is the omitted-optional sentinel the `*_js` ops interpret.
    // `to_string_radix_js` treats radix 10 (the declared default) as plain
    // `toString`.
    reg_format(
        linker,
        &engine,
        &string_ref,
        method_key("toString"),
        to_string_radix_js,
    )?;
    reg_format(
        linker,
        &engine,
        &string_ref,
        method_key("toFixed"),
        to_fixed_js,
    )?;
    reg_format(
        linker,
        &engine,
        &string_ref,
        method_key("toPrecision"),
        to_precision_js,
    )?;
    reg_format(
        linker,
        &engine,
        &string_ref,
        method_key("toExponential"),
        to_exponential_js,
    )?;

    // `Number#toJson` — no argument; non-finite values are not valid JSON and
    // render as `null`.
    let s = string_ref.clone();
    register_host_fn(
        linker,
        MODULE_NAME,
        method_key("toJson"),
        FuncType::new(&engine, [ValType::F64], [s]),
        |caller, params, results| {
            let n = read_f64(abi_arg(params, 0)?, "Number#toJson")?;
            let out = if n.is_finite() {
                format_number_js(n)
            } else {
                "null".to_string()
            };
            *abi_result(results, 0)? = string_val(caller, &out)?;
            Ok(())
        },
    )?;

    // `NumberConstructor#parseInt(s, radix)` — an omitted radix arrives as 0.
    let s = string_ref.clone();
    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("parseInt"),
        FuncType::new(&engine, [s, ValType::F64], [ValType::F64]),
        |caller, params, results| {
            let input = read_string_arg(caller, abi_arg(params, 0)?, "Number.parseInt")?;
            let radix = read_f64(abi_arg(params, 1)?, "Number.parseInt")?;
            *abi_result(results, 0)? = Val::F64(parse_int_with_radix(&input, radix).to_bits());
            Ok(())
        },
    )?;

    // `NumberConstructor#parseFloat(s)`.
    let s = string_ref.clone();
    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("parseFloat"),
        FuncType::new(&engine, [s], [ValType::F64]),
        |caller, params, results| {
            let input = read_string_arg(caller, abi_arg(params, 0)?, "Number.parseFloat")?;
            *abi_result(results, 0)? = Val::F64(parse_float_js(&input).to_bits());
            Ok(())
        },
    )?;

    // `Number(value)` — the conversion call-signature (`Dispatch::Static`, only
    // the boxed value arrives); see `number_ctor_call`. An omitted argument
    // arrives as `0` (see `call_value`).
    // Undefined-containing unions use the nullable erased object ABI.
    let obj_param = ValType::Ref(RefType::new(
        true,
        HeapType::ConcreteStruct(
            crate::runtime::intrinsic_types::build_intrinsic_types(&engine)?.object,
        ),
    ));
    register_host_fn(
        linker,
        MODULE_NAME,
        crate::mangle::call_signature(&crate::mangle::prelude("NumberConstructor")),
        FuncType::new(&engine, [obj_param], [ValType::F64]),
        |caller, params, results| {
            *abi_result(results, 0)? =
                Val::F64(number_ctor_call(caller, abi_arg(params, 0)?)?.to_bits());
            Ok(())
        },
    )?;

    // `NumberConstructor` predicates and the bare `globalThis` `isNaN`/`isFinite`
    // (which share bodies). The double import of the globals with the still-Wasm
    // prelude is fine — the prelude disappears once it's fully ported.
    reg_number_predicate(linker, &engine, ctor_key("isNaN"), f64::is_nan)?;
    reg_number_predicate(linker, &engine, ctor_key("isFinite"), f64::is_finite)?;
    reg_number_predicate(linker, &engine, ctor_key("isInteger"), is_integer)?;
    reg_number_predicate(linker, &engine, ctor_key("isSafeInteger"), is_safe_integer)?;
    reg_predicate(linker, &engine, global_key("isNaN"), f64::is_nan)?;
    reg_predicate(linker, &engine, global_key("isFinite"), f64::is_finite)?;

    Ok(())
}

pub fn declare(defs: &mut PackageDeclaration) {
    let n = || Param::new("value", Type::Number);
    let s = || Param::new("s", Type::String);

    declare_method(
        defs,
        "Number",
        crate::mangle::call_signature(&crate::mangle::prelude("NumberConstructor")),
        vec![call_value()],
        Type::Number,
    );

    // Instance methods: first param is the (implicit) `f64` receiver.
    declare_method(
        defs,
        "toString",
        method_key("toString"),
        vec![n(), Param::new("radix", Type::Number)],
        Type::String,
    );
    declare_method(
        defs,
        "toFixed",
        method_key("toFixed"),
        vec![n(), Param::new("digits", Type::Number)],
        Type::String,
    );
    declare_method(
        defs,
        "toPrecision",
        method_key("toPrecision"),
        vec![n(), Param::new("precision", Type::Number)],
        Type::String,
    );
    declare_method(
        defs,
        "toExponential",
        method_key("toExponential"),
        vec![n(), Param::new("fractionDigits", Type::Number)],
        Type::String,
    );
    declare_method(
        defs,
        "toJson",
        method_key("toJson"),
        vec![n()],
        Type::String,
    );

    // Statics: `Dispatch::Static` drops the receiver, so no receiver param.
    declare_method(
        defs,
        "parseInt",
        ctor_key("parseInt"),
        vec![s(), crate::runtime::host::parse_int_radix_param()],
        Type::Number,
    );
    declare_method(
        defs,
        "parseFloat",
        ctor_key("parseFloat"),
        vec![s()],
        Type::Number,
    );
    for pred in ["isNaN", "isFinite", "isInteger", "isSafeInteger"] {
        declare_method(
            defs,
            pred,
            ctor_key(pred),
            vec![Param::new("value", Type::Unknown)],
            Type::Boolean,
        );
    }
    // `globalThis.isNaN` / `globalThis.isFinite`.
    declare_method(defs, "isNaN", global_key("isNaN"), vec![n()], Type::Boolean);
    declare_method(
        defs,
        "isFinite",
        global_key("isFinite"),
        vec![n()],
        Type::Boolean,
    );

    // Constants: a value symbol per constant so the guest imports the global from
    // prelude-host (see `install_constants`) rather than the prelude. Covers both
    // the `NumberConstructor#` statics and the bare `globalThis` `NaN`/`Infinity`.
    for (name, _) in NUMBER_CONSTANTS {
        declare_const(defs, name, ctor_key(name));
    }
    for (name, _) in GLOBAL_CONSTANTS {
        declare_const(defs, name, global_key(name));
    }
}

/// Declare a readonly numeric constant as a value symbol under `mangled`.
fn declare_const(defs: &mut PackageDeclaration, name: &str, mangled: MangledName) {
    defs.values.insert(
        mangled.as_str().to_string(),
        ValueSymbol {
            name: name.to_string(),
            mangled_name: mangled,
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: Type::Number,
                doc: None,
            },
            type_only: false,
        },
    );
}

/// The `Number` statics and `globalThis` f64 constants, defined as host-owned
/// globals — the value-equivalent of a host fn (a constant has no body to run).
/// Store-bound, so this installs from the per-store path before the prelude
/// instantiates. Field names match what codegen imports from
/// [`MODULE_NAME`].
pub(crate) fn install_constants(
    linker: &mut Linker<StoreData>,
    store: &mut Store<StoreData>,
) -> wasmtime::Result<()> {
    let statics = NUMBER_CONSTANTS.iter().map(|&(n, v)| (ctor_key(n), v));
    let globals = GLOBAL_CONSTANTS.iter().map(|&(n, v)| (global_key(n), v));
    for (mangled, value) in statics.chain(globals) {
        // Mutable to match the `mutable: true` global import codegen emits for a
        // value symbol (const-ness is typecheck-enforced, not Wasm-enforced).
        let gty = GlobalType::new(ValType::F64, Mutability::Var);
        let global = Global::new(&mut *store, gty, Val::F64(value.to_bits()))?;
        linker.define(&mut *store, MODULE_NAME, mangled.as_str(), global)?;
    }
    Ok(())
}

/// Register an `(f64, f64) -> $string` formatter that may reject its argument
/// (out-of-range digits/radix → a thrown `Error`).
fn reg_format(
    linker: &mut Linker<StoreData>,
    engine: &wasmtime::Engine,
    string_ref: &ValType,
    key: MangledName,
    op: FormatOp,
) -> wasmtime::Result<()> {
    register_host_fn(
        linker,
        MODULE_NAME,
        key,
        FuncType::new(engine, [ValType::F64, ValType::F64], [string_ref.clone()]),
        move |caller, params, results| {
            let x = read_f64(abi_arg(params, 0)?, "Number formatter")?;
            let arg = read_f64(abi_arg(params, 1)?, "Number formatter")?;
            // Formatter argument rejections (radix/digits/precision out of
            // range) are spec `RangeError`s.
            let out = op(x, arg).map_err(crate::runtime::host::range_error)?;
            *abi_result(results, 0)? = string_val(caller, &out)?;
            Ok(())
        },
    )
}

/// Inspect a boxed value without coercing non-number inputs.
fn reg_number_predicate(
    linker: &mut Linker<StoreData>,
    engine: &wasmtime::Engine,
    key: MangledName,
    op: fn(f64) -> bool,
) -> wasmtime::Result<()> {
    let intr = crate::runtime::intrinsic_types::build_intrinsic_types(engine)?;
    register_host_fn(
        linker,
        MODULE_NAME,
        key,
        FuncType::new(
            engine,
            [ValType::Ref(RefType::new(
                true,
                HeapType::ConcreteStruct(intr.object),
            ))],
            [ValType::I32],
        ),
        move |caller, params, results| {
            *abi_result(results, 0)? = Val::I32(
                super::value::number_value(caller, abi_arg(params, 0)?)?.is_some_and(op) as i32,
            );
            Ok(())
        },
    )
}

/// Register an `(f64) -> boolean` predicate after caller-side numeric conversion.
fn reg_predicate(
    linker: &mut Linker<StoreData>,
    engine: &wasmtime::Engine,
    key: MangledName,
    op: fn(f64) -> bool,
) -> wasmtime::Result<()> {
    register_host_fn(
        linker,
        MODULE_NAME,
        key,
        FuncType::new(engine, [ValType::F64], [ValType::I32]),
        move |_caller, params, results| {
            let n = read_f64(abi_arg(params, 0)?, "Number predicate")?;
            *abi_result(results, 0)? = Val::I32(op(n) as i32);
            Ok(())
        },
    )
}

fn is_integer(n: f64) -> bool {
    n.is_finite() && n == n.trunc()
}

fn is_safe_integer(n: f64) -> bool {
    is_integer(n) && n.abs() <= MAX_SAFE_INTEGER
}

fn read_f64(val: &Val, name: &str) -> wasmtime::Result<f64> {
    match val {
        Val::F64(bits) => Ok(f64::from_bits(*bits)),
        other => Err(crate::runtime::host::type_error(format!(
            "{name} expects f64, got {other:?}"
        ))),
    }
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
        Dispatch, MethodSig, Param, PropertySig, Span, Type, TypeKind, TypeSymbol, ValueKind,
        ValueSymbol,
    };
    use std::collections::BTreeMap;
    defs.types.insert(
        "Number".to_string(),
        TypeSymbol {
            name: "Number".to_string(),
            mangled_name: crate::mangle::prelude("Number"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Interface { extends: Vec::new(), index: None, more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::from([
                    ("valueOf".to_string(), crate::runtime::prelude::value_of::signature(Type::Number)),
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
                                "/**\n * Returns this number formatted in the given base.\n * @param radix Base 2–36 (out of range throws a `RangeError`). Defaults to `10`.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "toFixed".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::with_default(
                                "digits",
                                Type::Number,
                                crate::DefaultValue::Number(0.0),
                            )],
                            ret: Type::String,
                            predicate: None,
                            doc: doc(
                                "/**\n * Fixed-point notation with exactly `digits` fraction digits — `(3.14159).toFixed(2)` is `\"3.14\"`.\n * @param digits 0–100 (out of range throws a `RangeError`). Defaults to `0`.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "toPrecision".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::with_default(
                                "precision",
                                Type::Number,
                                crate::DefaultValue::Number(f64::NAN),
                            )],
                            ret: Type::String,
                            predicate: None,
                            doc: doc(
                                "/**\n * Formats to `precision` significant digits, switching to exponential form for very large or small values.\n * @param precision 1–100 (out of range throws a `RangeError`). Omitted behaves like `toString()`.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "toExponential".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::with_default(
                                "fractionDigits",
                                Type::Number,
                                crate::DefaultValue::Number(f64::NAN),
                            )],
                            ret: Type::String,
                            predicate: None,
                            doc: doc(
                                "/**\n * Exponential notation — `(1234.5).toExponential(2)` is `\"1.23e+3\"`.\n * @param fractionDigits 0–100 fraction digits. Omitted uses as many digits as the value needs.\n */",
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
                                "/** Returns the JSON representation of this number. NaN and ±Infinity become `\"null\"` (JSON has no literal for either). */",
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
                doc: doc("/** The IEEE-754 double-precision number type. */"),
            },
            type_only: false,
        },
    );
    defs.types.insert(
        "NumberConstructor".to_string(),
        TypeSymbol {
            name: "NumberConstructor".to_string(),
            mangled_name: crate::mangle::prelude("NumberConstructor"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Interface { extends: Vec::new(), index: None, more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::from([
                    (
                        "isNaN".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::new("value", Type::Unknown)],
                            ret: Type::Boolean,
                            predicate: None,
                            doc: doc(
                                "/** Returns `true` when `value` is `NaN`. Non-number values return `false` without coercion. */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "isFinite".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::new("value", Type::Unknown)],
                            ret: Type::Boolean,
                            predicate: None,
                            doc: doc(
                                "/** Returns `true` when `value` is neither `NaN` nor ±`Infinity`. */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "isInteger".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::new("value", Type::Unknown)],
                            ret: Type::Boolean,
                            predicate: None,
                            doc: doc(
                                "/** Returns `true` when `value` is a finite whole number. */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "isSafeInteger".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::new("value", Type::Unknown)],
                            ret: Type::Boolean,
                            predicate: None,
                            doc: doc(
                                "/** Returns `true` when `value` is an integer that f64 represents exactly (|value| ≤ 2^53 − 1). */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "parseInt".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![
                                Param::new("s", Type::String),
                                crate::runtime::host::parse_int_radix_param(),
                            ],
                            ret: Type::Number,
                            predicate: None,
                            doc: doc(
                                "/**\n * Same as the global `parseInt` — parses the longest leading integer, ignoring trailing junk. Returns `NaN` when no prefix parses.\n * @param s The string to parse.\n * @param radix Base 2–36. `0`, omitted or `undefined` reads a `0x` prefix as base 16 and anything else as base 10.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "parseFloat".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::new("s", Type::String)],
                            ret: Type::Number,
                            predicate: None,
                            doc: doc(
                                "/**\n * Same as the global `parseFloat` — parses the longest leading decimal, ignoring trailing junk. Returns `NaN` when no prefix parses.\n * @param s The string to parse.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                ]),
                properties: BTreeMap::from([
                    (
                        "EPSILON".to_string(),
                        PropertySig {
                            ty: Type::Number,
                            readonly: true,
                            intrinsic: false,
                            optional: false,
                            doc: doc(
                                "/** The gap between 1 and the next representable double (2^-52). */",
                            ),
                        },
                    ),
                    (
                        "MAX_VALUE".to_string(),
                        PropertySig {
                            ty: Type::Number,
                            readonly: true,
                            intrinsic: false,
                            optional: false,
                            doc: doc("/** The largest finite double (≈1.7976931348623157e308). */"),
                        },
                    ),
                    (
                        "MIN_VALUE".to_string(),
                        PropertySig {
                            ty: Type::Number,
                            readonly: true,
                            intrinsic: false,
                            optional: false,
                            doc: doc("/** The smallest positive double (5e-324, subnormal). */"),
                        },
                    ),
                    (
                        "MAX_SAFE_INTEGER".to_string(),
                        PropertySig {
                            ty: Type::Number,
                            readonly: true,
                            intrinsic: false,
                            optional: false,
                            doc: doc("/** 2^53 − 1 — the largest exactly-representable integer. */"),
                        },
                    ),
                    (
                        "MIN_SAFE_INTEGER".to_string(),
                        PropertySig {
                            ty: Type::Number,
                            readonly: true,
                            intrinsic: false,
                            optional: false,
                            doc: doc("/** −(2^53 − 1). */"),
                        },
                    ),
                    (
                        "POSITIVE_INFINITY".to_string(),
                        PropertySig {
                            ty: Type::Number,
                            readonly: true,
                            intrinsic: false,
                            optional: false,
                            doc: doc("/** Same value as the global `Infinity`. */"),
                        },
                    ),
                    (
                        "NEGATIVE_INFINITY".to_string(),
                        PropertySig {
                            ty: Type::Number,
                            readonly: true,
                            intrinsic: false,
                            optional: false,
                            doc: doc("/** Same value as `-Infinity`. */"),
                        },
                    ),
                    (
                        "NaN".to_string(),
                        PropertySig {
                            ty: Type::Number,
                            readonly: true,
                            intrinsic: false,
                            optional: false,
                            doc: doc("/** Same value as the global `NaN`. */"),
                        },
                    ),
                ]),
                call: Some(MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![call_value()],
                            ret: Type::Number,
                            predicate: None,
                            doc: doc(
                                "/**\n * Convert a `number`, `boolean`, `string`, `bigint`, or `undefined` to a `number`.\n * - A number is returned as it is; called with no argument, the result is 0.\n * - A boolean becomes 1 for true or 0 for false.\n * - String input is parsed (empty / whitespace → 0, malformed → NaN); undefined becomes NaN.\n * - BigInt input is converted lossily to the nearest representable f64.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        }),
                construct: None,
                dispatch: Dispatch::Static,
                doc: doc(
                    "/** Constructor object for `number`. Accessed via the global `Number` binding. */",
                ),
            },
            type_only: false,
        },
    );
    defs.values.insert(
        "Number".to_string(),
        ValueSymbol {
            name: "Number".to_string(),
            mangled_name: crate::mangle::prelude("Number"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: Type::prelude_interface("NumberConstructor".to_string(), Vec::new()),
                doc: doc(
                    "/** The `Number` constructor — call `Number(x)` to convert a `number`, `string` or `bigint` to a number. */",
                ),
            },
            type_only: false,
        },
    );
    defs.values.insert(
        "NaN".to_string(),
        ValueSymbol {
            name: "NaN".to_string(),
            mangled_name: crate::mangle::prelude("NaN"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: Type::Number,
                doc: doc(
                    "/** Not-a-Number. Compares unequal to everything including itself — test with `isNaN(x)`. */",
                ),
            },
            type_only: false,
        },
    );
    defs.values.insert(
        "Infinity".to_string(),
        ValueSymbol {
            name: "Infinity".to_string(),
            mangled_name: crate::mangle::prelude("Infinity"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: Type::Number,
                doc: doc("/** Positive infinity. Negate (`-Infinity`) for negative infinity. */"),
            },
            type_only: false,
        },
    );
    defs.values.insert(
        "isNaN".to_string(),
        ValueSymbol {
            name: "isNaN".to_string(),
            mangled_name: crate::mangle::prelude("isNaN"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: ValueKind::Function {
                overloads: Vec::new(),
                generics: Default::default(),
                params: vec![Param::new("value", Type::Number)],
                ret: Type::Boolean,
                type_predicate: None,
                doc: doc("/** Returns `true` when `value` is `NaN`. */"),
            },
            type_only: false,
        },
    );
    defs.values.insert(
        "isFinite".to_string(),
        ValueSymbol {
            name: "isFinite".to_string(),
            mangled_name: crate::mangle::prelude("isFinite"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: ValueKind::Function {
                overloads: Vec::new(),
                generics: Default::default(),
                params: vec![Param::new("value", Type::Number)],
                ret: Type::Boolean,
                type_predicate: None,
                doc: doc(
                    "/** Returns `true` when `value` is an ordinary number — neither `NaN` nor ±`Infinity`. */",
                ),
            },
            type_only: false,
        },
    );
}
