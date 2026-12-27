//! The values that stand for static-dispatch bindings (`console`, `Number`,
//! `Temporal.Instant`) when one is used as a value rather than as the
//! receiver of a call. A constructor (`Number`, `Map`) is a closure, so
//! `typeof` gives "function" and JSON leaves it out as it does a function;
//! calling it converts as its call signature does (`Number(value)`), or
//! throws for a constructor without one (`Map`). `console` is an object with
//! no fields. Each carries its own vtable whose `toString` gives the binding's
//! JavaScript string form (`[object console]`,
//! `function Number() { [native code] }`); the other slots are the closure's
//! or plain object's. One value is kept per tag, so every read of a binding
//! is the same value.

use wasmtime::{ArrayRef, ArrayRefPre, Caller, Func, Global, GlobalType, Mutability, StructRef};
use wasmtime::{FieldType, Finality, StorageType, StructRefPre, StructType, Val, ValType};

use crate::ValueKind;
use crate::runtime::StoreData;
use crate::runtime::fuel::{host_func, host_func_async};
use crate::runtime::host::{
    abi_result, host_closure_vtable, host_object_vtable, host_value_async, throw_host_error,
    type_error, write_submilli_string_struct,
};
use crate::runtime::intrinsic_types::{IntrinsicTypes, intrinsic_types};
use crate::runtime::prelude::iterator::{iterator_result_struct, value_closure_type};
use crate::runtime::prelude::vtable::read_string_units;

pub(super) fn static_value(caller: &mut Caller<'_, StoreData>, tag: &Val) -> wasmtime::Result<Val> {
    let key = read_string_units(caller, tag, "static value tag")?;
    if let Some(global) = caller.data().static_values.get(&key).copied() {
        return Ok(global.get(&mut *caller));
    }
    let value = build_static_value_object(caller, *tag)?;
    let ty = GlobalType::new(
        ValType::Ref(wasmtime::RefType::new(true, wasmtime::HeapType::Any)),
        Mutability::Const,
    );
    let global = Global::new(&mut *caller, ty, value)?;
    caller.data_mut().static_values.insert(key, global);
    Ok(value)
}

/// What a static value's vtable records about its binding, besides its text.
enum StaticBinding {
    /// A constructor with a native interface (`Number`), through which its
    /// members dispatch.
    Interface(String),
    /// A class read as a value, which `new` constructs.
    Class(String),
}

impl StaticBinding {
    /// The vtable records a binding as one string: a class's mangled name
    /// after this prefix, which no interface's mangled name starts with.
    const CLASS_PREFIX: &str = "class:";

    fn encode(&self) -> String {
        match self {
            Self::Interface(interface) => interface.clone(),
            Self::Class(class) => format!("{}{class}", Self::CLASS_PREFIX),
        }
    }

    fn decode(text: String) -> Self {
        match text.strip_prefix(Self::CLASS_PREFIX) {
            Some(class) => Self::Class(class.to_owned()),
            None => Self::Interface(text),
        }
    }
}

/// The value a class read as a value is (`ClassValue`): a constructor that
/// behaves as JavaScript's does. It is a closure whose call throws a
/// `TypeError` (a class can't be called without `new`), whose `String` is
/// `function C() { [native code] }`, and whose environment holds `construct`,
/// the closure through which `new` constructs the class. One value is kept per
/// class, so every read is the same value.
pub(super) fn class_value(
    caller: &mut Caller<'_, StoreData>,
    class: &Val,
    construct: &Val,
) -> wasmtime::Result<Val> {
    let units = read_string_units(caller, class, "class value name")?;
    let class = String::from_utf16_lossy(&units);
    let binding = StaticBinding::Class(class.clone()).encode();
    // Cached under its binding, which no other static value's key is.
    let key: Vec<u16> = binding.encode_utf16().collect();
    if let Some(global) = caller.data().static_values.get(&key).copied() {
        return Ok(global.get(&mut *caller));
    }
    crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::SCAN, units.len() as u64)?;
    let local = crate::mangle::unescape_segment(
        class
            .rsplit_once('#')
            .map_or(class.as_str(), |(_, local)| local),
    );
    let text = format!("function {local}() {{ [native code] }}");
    let message = format!("Class constructor {local} cannot be invoked without 'new'");
    let intr = intrinsic_types(&mut *caller)?;
    let closure_vtable = host_closure_vtable(caller)?;
    let vtable = build_static_value_vtable(caller, &intr, &closure_vtable, text, Some(binding))?;
    let value = build_throwing_closure(caller, &intr, *construct, vtable, message)?;
    let ty = GlobalType::new(
        ValType::Ref(wasmtime::RefType::new(true, wasmtime::HeapType::Any)),
        Mutability::Const,
    );
    let global = Global::new(&mut *caller, ty, value)?;
    caller.data_mut().static_values.insert(key, global);
    Ok(value)
}

/// The closure through which `new` constructs the class, if `value` is a
/// class value.
pub(in crate::runtime::prelude) fn class_value_constructor(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
) -> wasmtime::Result<Option<Val>> {
    // A class value is a closure: a static vtable on anything else is
    // another kind of value's.
    if !super::super::value::is_callable(caller, value)? {
        return Ok(None);
    }
    let Val::AnyRef(Some(reference)) = value else {
        return Ok(None);
    };
    let Some(object) = reference.as_struct(&mut *caller)? else {
        return Ok(None);
    };
    let Some(StaticBinding::Class(_)) = static_binding(caller, &object)? else {
        return Ok(None);
    };
    // The construct closure is the class value's environment.
    Ok(Some(object.field(&mut *caller, 2)?))
}

fn build_static_value_object(
    caller: &mut Caller<'_, StoreData>,
    tag: Val,
) -> wasmtime::Result<Val> {
    let intr = intrinsic_types(&mut *caller)?;
    let text = String::from_utf16_lossy(&read_string_units(caller, &tag, "static value tag")?);
    // Codegen's `static_value_tag` gives constructors their native-function
    // text and every other binding `[object name]`, so the text says which.
    if let Some(signature) = text.strip_prefix("function ") {
        crate::runtime::fuel::charge(
            &mut *caller,
            crate::runtime::fuel::SCAN,
            signature.len() as u64,
        )?;
        let name = signature
            .split_once('(')
            .map_or(signature, |(name, _)| name);
        let interface = constructor_interface(name);
        let local = name.rsplit_once('#').map_or(name, |(_, local)| local);
        let message = format!("{local} used as a value can't be called");
        let text = if local == name {
            text
        } else {
            format!("function {local}() {{ [native code] }}")
        };
        let closure_vtable = host_closure_vtable(caller)?;
        let vtable = build_static_value_vtable(
            caller,
            &intr,
            &closure_vtable,
            text,
            interface.map(|interface| StaticBinding::Interface(interface.to_string()).encode()),
        )?;
        if let Some((key, function)) =
            interface.and_then(|interface| call_signature_function(caller, interface))
        {
            return build_converting_closure(caller, &intr, tag, vtable, key, function);
        }
        return build_throwing_closure(caller, &intr, tag, vtable, message);
    }
    build_namespace_object(caller, &intr, text)
}

fn constructor_interface(name: &str) -> Option<&'static crate::MangledName> {
    let (prelude, _, _) = crate::runtime::prelude::cached_runtime_package_declarations();
    let prelude = prelude.first()?;
    let mut path = name.split('#');
    let local = path.next_back()?;
    let mut values = &prelude.values;
    let mut namespaces = &prelude.namespaces;
    for part in path {
        let namespace = namespaces.get(part)?;
        values = &namespace.values;
        namespaces = &namespace.namespaces;
    }
    let symbol = values.get(local)?;
    let ValueKind::Const { ty, .. } = &symbol.kind else {
        return None;
    };
    Some(&prelude.static_interface_of(ty)?.mangled_name)
}

/// The host function behind the call signature of the constructor bound to
/// the interface (`NumberConstructor#<call>` for `Number`).
fn call_signature_function(
    caller: &Caller<'_, StoreData>,
    interface: &crate::MangledName,
) -> Option<(String, Func)> {
    let key = crate::mangle::call_signature(interface).as_str().to_owned();
    let function = caller
        .data()
        .host_abi
        .as_ref()?
        .member_functions
        .get(&key)
        .copied()?;
    Some((key, function))
}

/// A closure that converts its arguments as the constructor's call signature
/// does, so a value typed by an interface with a call signature
/// (`const f: FromNumber = Number`), or cast from `unknown` to a function type,
/// calls `Number(v)`. Its environment carries the signature's defaults, so a
/// call that omits an argument gets the default the signature declares
/// (`Number()` is 0). A failure, such as `BigInt(null)`, throws a catchable error.
fn build_converting_closure(
    caller: &mut Caller<'_, StoreData>,
    intr: &IntrinsicTypes,
    tag: Val,
    vtable: Val,
    key: String,
    function: Func,
) -> wasmtime::Result<Val> {
    let arity = function.ty(&*caller).params().len();
    let env = match super::super::member::builtin_parameters(&key) {
        Some(parameters) => super::super::arguments::with_metadata(caller, tag, parameters)?,
        None => tag,
    };
    let (function_ty, closure_ty) = value_closure_type(caller.engine(), intr, arity)?;
    let convert = host_value_async(&mut *caller, function_ty, move |caller, params| {
        Box::new(async move {
            // The closure ABI passes its environment first. The callers bind the
            // arguments by the parameters it carries, so a rest is packed already.
            let args = params.get(1..).unwrap_or_default();
            super::super::member::call_bound_builtin(caller, function, None, args).await
        })
    });
    let closure_pre = StructRefPre::new(&mut *caller, closure_ty);
    let property_state = super::super::closure::new_property_state(caller)?;
    let closure = StructRef::new(
        &mut *caller,
        &closure_pre,
        &[
            vtable,
            Val::FuncRef(Some(convert)),
            env,
            property_state,
            Val::I64(0),
        ],
    )?;
    Ok(Val::AnyRef(Some(closure.to_anyref())))
}

/// A closure whose function throws a `TypeError`, as JavaScript does when a
/// constructor without a call signature is called without `new` (`Map()`).
/// Its type declares no call, but a value cast from `unknown` to a function
/// type can still reach one.
fn build_throwing_closure(
    caller: &mut Caller<'_, StoreData>,
    intr: &IntrinsicTypes,
    tag: Val,
    vtable: Val,
    message: String,
) -> wasmtime::Result<Val> {
    let (function_ty, closure_ty) = value_closure_type(caller.engine(), intr, 0)?;
    let function = host_func(&mut *caller, function_ty, move |caller, _, _| {
        Err(throw_host_error(caller, type_error(message.clone())))
    });
    let closure_pre = StructRefPre::new(&mut *caller, closure_ty);
    let property_state = super::super::closure::new_property_state(caller)?;
    let closure = StructRef::new(
        &mut *caller,
        &closure_pre,
        &[
            vtable,
            Val::FuncRef(Some(function)),
            tag,
            property_state,
            Val::I64(0),
        ],
    )?;
    Ok(Val::AnyRef(Some(closure.to_anyref())))
}

/// An object with no own keys, so key enumeration and JSON see `{}` as for
/// Node's `console` minus its methods. The iterator's result object has the
/// plain object shape this needs.
fn build_namespace_object(
    caller: &mut Caller<'_, StoreData>,
    intr: &IntrinsicTypes,
    text: String,
) -> wasmtime::Result<Val> {
    let object_vtable = host_object_vtable(caller)?;
    let vtable = build_static_value_vtable(caller, intr, &object_vtable, text, None)?;
    let names_pre = ArrayRefPre::new(&mut *caller, intr.field_names.clone());
    let names = ArrayRef::new_fixed(&mut *caller, &names_pre, &[])?;
    let fields_pre = ArrayRefPre::new(&mut *caller, intr.object_fields.clone());
    let fields = ArrayRef::new_fixed(&mut *caller, &fields_pre, &[])?;
    let object_ty = iterator_result_struct(caller.engine(), intr)?;
    let object_pre = StructRefPre::new(&mut *caller, object_ty);
    let object = StructRef::new(
        &mut *caller,
        &object_pre,
        &[
            vtable,
            Val::AnyRef(Some(names.to_anyref())),
            Val::AnyRef(Some(fields.to_anyref())),
            Val::AnyRef(None),
        ],
    )?;
    Ok(Val::AnyRef(Some(object.to_anyref())))
}

/// Preserve the binding's string form and record its encoded
/// [`StaticBinding`]: a constructor's native interface for member dispatch
/// through structural views, or the class a class value constructs.
fn build_static_value_vtable(
    caller: &mut Caller<'_, StoreData>,
    intr: &IntrinsicTypes,
    base: &Val,
    text: String,
    binding: Option<String>,
) -> wasmtime::Result<Val> {
    let Val::AnyRef(Some(base)) = base else {
        return Err(wasmtime::Error::msg("static value base vtable is null"));
    };
    let base = base
        .as_struct(&mut *caller)?
        .ok_or_else(|| wasmtime::Error::msg("static value base vtable is not a struct"))?;
    crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::HASH, text.len() as u64)?;
    let to_string = host_func_async(
        &mut *caller,
        intr.to_string_fn.clone(),
        move |mut caller, _, results| {
            let text = text.clone();
            Box::new(async move {
                let value = write_submilli_string_struct(&mut caller, &text)?;
                *abi_result(results, 0)? = Val::AnyRef(Some(value.to_anyref()));
                Ok(())
            })
        },
    );
    crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::ELEM, 6)?;
    let mut slots = vec![
        Val::FuncRef(Some(to_string)),
        base.field(&mut *caller, 1)?,
        base.field(&mut *caller, 2)?,
        base.field(&mut *caller, 3)?,
    ];
    let ty = if let Some(binding) = binding {
        // Slot 4 is reserved for a closure adapter's original function.
        slots.push(Val::null_any_ref());
        slots.push(Val::AnyRef(Some(
            write_submilli_string_struct(caller, &binding)?.to_anyref(),
        )));
        static_vtable_type(caller, intr)?
    } else {
        intr.vtable.clone()
    };
    let pre = StructRefPre::new(&mut *caller, ty);
    let vtable = StructRef::new(&mut *caller, &pre, &slots)?;
    Ok(Val::AnyRef(Some(vtable.to_anyref())))
}

// A typed vtable extension identifies a constructor without relying on its
// printable name, closure environment (which adapters can wrap), or static type.
fn static_vtable_type(
    caller: &mut Caller<'_, StoreData>,
    intr: &IntrinsicTypes,
) -> wasmtime::Result<StructType> {
    if let Some(ty) = &caller.data().static_value_vtable_type {
        return Ok(ty.clone());
    }
    crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::ELEM, 6)?;
    let mut fields: Vec<_> = intr.vtable.fields().collect();
    fields.push(FieldType::new(
        Mutability::Const,
        StorageType::ValType(ValType::Ref(wasmtime::RefType::new(
            true,
            wasmtime::HeapType::Any,
        ))),
    ));
    fields.push(FieldType::new(
        Mutability::Const,
        StorageType::ValType(ValType::Ref(wasmtime::RefType::new(
            false,
            wasmtime::HeapType::ConcreteStruct(intr.string.clone()),
        ))),
    ));
    let ty = crate::runtime::gc_singleton::singleton_struct(
        caller.engine(),
        Finality::Final,
        Some(intr.vtable.clone()),
        fields,
    )?;
    caller.data_mut().static_value_vtable_type = Some(ty.clone());
    Ok(ty)
}

/// The native interface of a constructor's static value (`Number`'s).
pub(in crate::runtime::prelude) fn static_interface(
    caller: &mut Caller<'_, StoreData>,
    object: &wasmtime::Rooted<StructRef>,
) -> wasmtime::Result<Option<String>> {
    Ok(match static_binding(caller, object)? {
        Some(StaticBinding::Interface(interface)) => Some(interface),
        _ => None,
    })
}

/// The [`StaticBinding`] a static value's vtable records.
fn static_binding(
    caller: &mut Caller<'_, StoreData>,
    object: &wasmtime::Rooted<StructRef>,
) -> wasmtime::Result<Option<StaticBinding>> {
    let Some(ty) = caller.data().static_value_vtable_type.clone() else {
        return Ok(None);
    };
    let Val::AnyRef(Some(vtable)) = object.field(&mut *caller, 0)? else {
        return Err(crate::runtime::host::fatal_host_error(
            "object vtable missing",
        ));
    };
    let vtable = vtable.unwrap_struct(&mut *caller)?;
    if !vtable.matches_ty(&*caller, &ty)? {
        return Ok(None);
    }
    let binding = vtable.field(&mut *caller, 5)?;
    let text = crate::runtime::host::read_string_arg(caller, &binding, "static binding")?;
    Ok(Some(StaticBinding::decode(text)))
}
