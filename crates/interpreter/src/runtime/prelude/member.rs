//! Lookup members on live receivers before evaluating call arguments.

use super::arguments::Parameters;
use super::{MODULE_NAME, declare_method, value};
use crate::runtime::host::{abi_arg, abi_result};
use crate::runtime::intrinsic_types::{build_intrinsic_types, intrinsic_types};
use crate::runtime::{StoreData, host};
use crate::{PackageDeclaration, Param, Type};
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;
use wasmtime::{Caller, Func, FuncType, HeapType, Linker, RefType, Store, Val, ValType};

pub(crate) fn functions(
    linker: &Linker<StoreData>,
    store: &mut Store<StoreData>,
) -> BTreeMap<String, Func> {
    super::package_declaration()
        .values
        .values()
        .filter(|symbol| is_public_prelude_member(symbol))
        .filter_map(|symbol| {
            let key = symbol.mangled_name.as_str();
            let wasmtime::Extern::Func(function) =
                linker.get(&mut *store, MODULE_NAME, key).ok()?
            else {
                return None;
            };
            Some((key.to_owned(), function))
        })
        .collect()
}

/// Constant globals declared by the prelude, alongside its member functions.
pub(crate) fn constants(
    linker: &Linker<StoreData>,
    store: &mut Store<StoreData>,
) -> BTreeMap<String, wasmtime::Global> {
    super::package_declaration()
        .values
        .values()
        .filter(|symbol| is_public_prelude_member(symbol))
        .filter_map(|symbol| {
            let key = symbol.mangled_name.as_str();
            let wasmtime::Extern::Global(global) =
                linker.get(&mut *store, MODULE_NAME, key).ok()?
            else {
                return None;
            };
            Some((key.to_owned(), global))
        })
        .collect()
}

/// `#`-prefixed prelude member names (such as `ObjectConstructor`'s `#toJson`
/// and `#getField`) are compiler-internal helpers excluded from dynamic member
/// dispatch.
fn is_public_prelude_member(symbol: &crate::ValueSymbol) -> bool {
    !crate::mangle::last_segment(&symbol.mangled_name).starts_with('#')
}

pub(super) fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = build_intrinsic_types(&engine)?;
    let object = ValType::Ref(RefType::new(true, HeapType::ConcreteStruct(intr.object)));
    for (name, arity) in HELPERS {
        host::register_host_fn_async(
            linker,
            MODULE_NAME,
            crate::mangle::prelude(&format!("__value_{name}")),
            FuncType::new(&engine, vec![object.clone(); arity], [object.clone()]),
            move |caller, params, results| {
                Box::pin(async move {
                    *abi_result(results, 0)? = match name {
                        "member" => lookup(caller, params).await?,
                        "call" => call_token(caller, params)?,
                        "construct" => construct_token(caller, params)?,
                        "invoke" => {
                            invoke(caller, abi_arg(params, 0)?, abi_arg(params, 1)?).await?
                        }
                        "invoke_defaults" => invoke_defaults(caller, params).await?,
                        "defaults_fit" => defaults_fit(caller, params)?,
                        _ => property(caller, params).await?,
                    };
                    Ok(())
                })
            },
        )?;
    }
    Ok(())
}

/// The live-member helpers and their arities. `call` and `construct`
/// resolve a signature, which has no name: `(value, interface, receiver)` and
/// `(value, interface)`.
const HELPERS: [(&str, usize); 7] = [
    ("member", 3),
    ("call", 3),
    ("construct", 2),
    ("invoke", 2),
    ("property", 3),
    ("invoke_defaults", 3),
    ("defaults_fit", 4),
];

pub(super) fn declare(defs: &mut PackageDeclaration) {
    for (name, arity) in HELPERS {
        declare_method(
            defs,
            name,
            crate::mangle::prelude(&format!("__value_{name}")),
            (0..arity)
                .map(|i| Param::new(format!("arg{i}"), Type::Unknown))
                .collect(),
            Type::Unknown,
        );
    }
}

/// The call token for the member `params[1]` of `params[0]`, read as a
/// member of the interface `params[2]` when the value names none of its own.
async fn lookup(caller: &mut Caller<'_, StoreData>, params: &[Val]) -> wasmtime::Result<Val> {
    require_receiver(caller, abi_arg(params, 0)?)?;
    let name = host::read_string_arg(caller, abi_arg(params, 1)?, "member")?;
    // An optional conversion field left out has no method; the call then
    // takes the inherited conversion, as `String(value)` does.
    let method = value::conversion_method(caller, abi_arg(params, 0)?, &name).await?;
    let key = if method.is_some() {
        String::new()
    } else {
        let interface = match receiver_interface(caller, abi_arg(params, 0)?)? {
            Some(interface) => interface,
            None => host::read_string_arg(caller, abi_arg(params, 2)?, "interface")?,
        };
        let member_name =
            if name == "iterator" && interface == crate::mangle::prelude("Array").as_str() {
                "values"
            } else {
                name.as_str()
            };
        crate::mangle::extend_name(&interface, member_name)
            .as_str()
            .to_owned()
    };
    let key = Val::AnyRef(Some(
        host::write_submilli_string_struct(caller, &key)?.to_anyref(),
    ));
    Ok(Val::AnyRef(Some(
        host::write_submilli_array_struct(
            caller,
            &[
                *abi_arg(params, 0)?,
                key,
                method.unwrap_or(Val::null_any_ref()),
            ],
        )?
        .to_anyref(),
    )))
}

/// The call token for a value called through its interface's call signature
/// (`__value_call(value, interface, receiver)`): a callable value is called
/// itself, with `receiver` as its `this`; any other value runs the interface's
/// host function for the signature, which a prelude constructor declares.
fn call_token(caller: &mut Caller<'_, StoreData>, params: &[Val]) -> wasmtime::Result<Val> {
    let value = *abi_arg(params, 0)?;
    require_receiver(caller, &value)?;
    if value::is_callable(caller, &value)? {
        return write_token(caller, *abi_arg(params, 2)?, "", value);
    }
    let interface = host::read_string_arg(caller, abi_arg(params, 1)?, "interface")?;
    let key = crate::mangle::call_signature(&interface);
    write_token(caller, value, key.as_str(), Val::null_any_ref())
}

/// The call token for `new value(…)` through its interface's construct
/// signature (`__value_construct(value, interface)`). The Object interface
/// denotes a dynamic construct, so use the constructor interface carried by
/// the value. Retaining Object when there is no tag defers the TypeError
/// until after argument evaluation because Object has no construct signature.
fn construct_token(caller: &mut Caller<'_, StoreData>, params: &[Val]) -> wasmtime::Result<Val> {
    static OBJECT: LazyLock<crate::MangledName> =
        LazyLock::new(|| crate::mangle::prelude("Object"));

    let value = *abi_arg(params, 0)?;
    // A class read as a value constructs through the closure it carries,
    // whatever interface types it.
    let original = super::closure::original(caller, value)?;
    if let Some(construct) =
        super::object::static_value::class_value_constructor(caller, &original)?
    {
        return write_token(caller, Val::null_any_ref(), "", construct);
    }
    let mut interface = host::read_string_arg(caller, abi_arg(params, 1)?, "interface")?;
    if interface == OBJECT.as_str() {
        if let Some(actual) = live_constructor_interface(caller, value)? {
            interface = actual;
        }
    } else {
        require_receiver(caller, &value)?;
    }
    crate::runtime::fuel::charge(
        &mut *caller,
        crate::runtime::fuel::COPY,
        interface.len() as u64,
    )?;
    let key = crate::mangle::construct_signature(&interface);
    write_token(caller, value, key.as_str(), Val::null_any_ref())
}

fn live_constructor_interface(
    caller: &mut Caller<'_, StoreData>,
    value: Val,
) -> wasmtime::Result<Option<String>> {
    // Class instance vtables use different slots from closure adapters.
    if !value::is_callable(caller, &value)? {
        return Ok(None);
    }
    let Val::AnyRef(Some(reference)) = super::closure::original(caller, value)? else {
        return Ok(None);
    };
    let Some(object) = reference.as_struct(&mut *caller)? else {
        return Ok(None);
    };
    super::object::static_interface(caller, &object)
}

/// A call token, `[receiver, key, method]`: an empty `key` calls `method`,
/// any other names a host member function.
fn write_token(
    caller: &mut Caller<'_, StoreData>,
    receiver: Val,
    key: &str,
    method: Val,
) -> wasmtime::Result<Val> {
    let key = Val::AnyRef(Some(
        host::write_submilli_string_struct(caller, key)?.to_anyref(),
    ));
    Ok(Val::AnyRef(Some(
        host::write_submilli_array_struct(caller, &[receiver, key, method])?.to_anyref(),
    )))
}

async fn invoke(
    caller: &mut Caller<'_, StoreData>,
    token: &Val,
    args: &Val,
) -> wasmtime::Result<Val> {
    let token = super::array::read_array(caller, token, "member")?;
    let args = super::array::read_array(caller, args, "arguments")?;
    let [receiver, key, method] = token.as_slice() else {
        return Err(host::fatal_host_error("invalid member call token"));
    };
    let key = host::read_string_arg(caller, key, "member key")?;
    if key.is_empty() {
        if !value::is_callable(caller, method)? {
            return Err(host::type_error("Member is not callable"));
        }
        let closure = super::closure::read_callback(caller, method, "method")?;
        if matches!(receiver, Val::AnyRef(None)) {
            return closure.call_dynamic(caller, &args).await;
        }
        return closure.call_with_receiver(caller, *receiver, &args).await;
    }
    let function = caller
        .data()
        .host_abi
        .as_ref()
        .and_then(|abi| abi.member_functions.get(&key))
        .copied();
    if let Some(function) = function {
        return call_builtin(caller, function, Some(*receiver), &args, &key).await;
    }
    let slot = if key.ends_with("#toString") {
        Some(0)
    } else if key.ends_with("#toJson") {
        Some(1)
    } else {
        None
    };
    if let Some(slot) = slot {
        return super::vtable::dispatch_vtable_slot(caller, receiver, slot, &[]).await;
    }
    Err(host::type_error("Member is not callable"))
}

fn defaults_fit(caller: &mut Caller<'_, StoreData>, params: &[Val]) -> wasmtime::Result<Val> {
    let argument_count = host::read_boxed_number(caller, abi_arg(params, 1)?, "arity")? as usize;
    let results = host::read_boxed_number(caller, abi_arg(params, 2)?, "return convention")?;
    let results = (results >= 0.0).then_some(results as usize);
    let ends_in_rest = host::read_boxed_number(caller, abi_arg(params, 3)?, "rest")? != 0.0;
    let fits = value::is_callable(caller, abi_arg(params, 0)?)? && {
        // A cast adapts to its target by calling what an adapter ultimately
        // wraps, so that original decides: its parameters, and its result
        // count when the target names one. A `void` closure returns
        // `undefined`, so either convention has one result.
        let original_ref = super::closure::original(caller, *abi_arg(params, 0)?)?;
        let original = super::closure::read(caller, &original_ref, "function")?;
        let returns_fit = results
            .is_none_or(|expected_results| original.result_count(caller) == expected_results);
        returns_fit
            && if ends_in_rest {
                original.ends_in_rest(caller, argument_count)?
            } else {
                original.accepts_arguments(caller, argument_count)?
            }
    };
    box_result(caller, Val::I32(i32::from(fits)))
}

async fn invoke_defaults(
    caller: &mut Caller<'_, StoreData>,
    params: &[Val],
) -> wasmtime::Result<Val> {
    if !value::is_callable(caller, abi_arg(params, 0)?)? {
        return Err(host::type_error("Value is not callable"));
    }
    let args = super::array::read_array(caller, abi_arg(params, 2)?, "arguments")?;
    let function = super::closure::original(caller, *abi_arg(params, 0)?)?;
    super::closure::read(caller, &function, "function")?
        .call_with_receiver(caller, *abi_arg(params, 1)?, &args)
        .await
}

/// Call the prelude host function `key` names with `args` bound to its
/// declared parameters, after `receiver` unless the function is static.
pub(super) async fn call_builtin(
    caller: &mut Caller<'_, StoreData>,
    function: Func,
    receiver: Option<Val>,
    args: &[Val],
    key: &str,
) -> wasmtime::Result<Val> {
    let params = builtin_parameters(key);
    let args = if let Some(params) = params {
        super::arguments::bind(caller, params, args)?
    } else {
        args.to_vec()
    };
    let receiver = if is_static_member(caller, key)? {
        None
    } else {
        receiver
    };
    call_bound_builtin(caller, function, receiver, &args).await
}

/// Invoke a native function after its caller has applied defaults and packed rest arguments.
pub(super) async fn call_bound_builtin(
    caller: &mut Caller<'_, StoreData>,
    function: Func,
    receiver: Option<Val>,
    args: &[Val],
) -> wasmtime::Result<Val> {
    crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::ELEM, args.len() as u64)?;
    let values: Vec<Val> = receiver.into_iter().chain(args.iter().copied()).collect();
    let signature = function.ty(&*caller);
    let mut inputs = Vec::new();
    for (index, slot) in signature.params().enumerate() {
        let value = match values.get(index) {
            Some(value) => *value,
            None => super::undefined::value(caller)?,
        };
        inputs.push(coerce(caller, value, &slot).await?);
    }
    let mut outputs: Vec<_> = signature
        .results()
        .map(|ty| match ty {
            ValType::F64 => Val::F64(0),
            ValType::I32 => Val::I32(0),
            _ => Val::null_any_ref(),
        })
        .collect();
    crate::runtime::stack::call_guest_async(caller, function, &inputs, &mut outputs).await?;
    match outputs.first().copied() {
        Some(result) => box_result(caller, result),
        None => super::undefined::value(caller),
    }
}

async fn coerce(
    caller: &mut Caller<'_, StoreData>,
    input: Val,
    slot: &ValType,
) -> wasmtime::Result<Val> {
    if fits_slot(caller, &input, slot)? {
        return Ok(input);
    }
    match slot {
        ValType::F64 => Ok(Val::F64(value::to_number(caller, &input).await?.to_bits())),
        ValType::I32 => Ok(Val::I32(value::truthy(caller, &input)? as i32)),
        ValType::Ref(reference)
            if reference.heap_type()
                == &HeapType::ConcreteStruct(intrinsic_types(&mut *caller)?.string.clone()) =>
        {
            let primitive = value::primitive_with_hint(caller, &input, true).await?;
            let units = value::string(caller, primitive)?;
            Ok(Val::AnyRef(Some(
                host::write_submilli_string_struct_units(caller, &units)?.to_anyref(),
            )))
        }
        _ => Err(host::type_error("Invalid method argument")),
    }
}

/// Builtin method and signature parameters, collected once by symbol.
static BUILTIN_PARAMETERS: LazyLock<HashMap<String, Parameters>> = LazyLock::new(|| {
    let mut parameters = HashMap::new();
    for symbol in prelude_types() {
        let crate::TypeKind::Interface {
            methods,
            call,
            construct,
            ..
        } = &symbol.kind
        else {
            continue;
        };
        let interface = &symbol.mangled_name;
        let members = methods
            .iter()
            .map(|(method, signature)| (crate::mangle::extend(interface, method), signature))
            .chain(
                call.as_ref()
                    .map(|signature| (crate::mangle::call_signature(interface), signature)),
            )
            .chain(
                construct
                    .as_ref()
                    .map(|signature| (crate::mangle::construct_signature(interface), signature)),
            );
        for (key, signature) in members {
            let key = key.as_str().to_owned();
            parameters.entry(key).or_insert_with(|| {
                crate::codegen::call_arguments::param_call_params(host_parameters(signature))
                    .expect(
                        "built-in prelude parameter types stay within type depth and work limits",
                    )
            });
        }
    }
    parameters
});

/// The parameters of `signature`'s host function. An overloaded member has one
/// host function, whose parameters are those of the signature that ends in a
/// rest parameter, as that one takes the arguments of every other, or else of
/// the first signature.
fn host_parameters(signature: &crate::MethodSig) -> &[crate::Param] {
    std::iter::once(&signature.params)
        .chain(signature.overloads.iter().map(|overload| &overload.params))
        .find(|params| params.last().is_some_and(|param| param.rest))
        .unwrap_or(&signature.params)
}

pub(super) fn builtin_parameters(key: &str) -> Option<&'static Parameters> {
    BUILTIN_PARAMETERS.get(key)
}

pub(super) fn box_result(caller: &mut Caller<'_, StoreData>, result: Val) -> wasmtime::Result<Val> {
    match result {
        Val::F64(bits) => Ok(Val::AnyRef(Some(
            host::write_boxed_number_struct(caller, f64::from_bits(bits))?.to_anyref(),
        ))),
        Val::I32(value) => Ok(Val::AnyRef(Some(
            box_boolean(caller, value != 0)?.to_anyref(),
        ))),
        _ => Ok(result),
    }
}

async fn property(caller: &mut Caller<'_, StoreData>, params: &[Val]) -> wasmtime::Result<Val> {
    require_receiver(caller, abi_arg(params, 0)?)?;
    let name = host::read_string_arg(caller, abi_arg(params, 1)?, "property")?;
    if let Some(value) = super::regex::try_match_metadata(caller, abi_arg(params, 0)?, &name)? {
        return Ok(value);
    }
    if name == "raw"
        && let Some(raw) = super::array::template_raw(caller, abi_arg(params, 0)?)?
    {
        return Ok(raw);
    }
    if let Some(value) = value::conversion_method(caller, abi_arg(params, 0)?, &name).await? {
        return Ok(value);
    }
    let interface = receiver_interface(caller, abi_arg(params, 0)?)?;
    if name == "length"
        && interface.as_deref().is_some_and(|name| {
            [
                "submilli:prelude#String",
                "submilli:prelude#Array",
                "submilli:prelude#Uint8Array",
            ]
            .contains(&name)
        })
    {
        let len = if interface.as_deref() == Some("submilli:prelude#Array") {
            crate::runtime::array_storage::ArrayStorage::read(caller, abi_arg(params, 0)?)?.len
        } else {
            let Val::AnyRef(Some(reference)) = *abi_arg(params, 0)? else {
                return Err(host::fatal_host_error("invalid intrinsic length receiver"));
            };
            let object = reference.unwrap_struct(&mut *caller)?;
            let Val::AnyRef(Some(backing)) = object.field(&mut *caller, 1)? else {
                return Err(host::fatal_host_error("invalid intrinsic backing"));
            };
            backing.unwrap_array(&mut *caller)?.len(&mut *caller)?
        };
        return box_result(caller, Val::F64((len as f64).to_bits()));
    }
    let token = lookup(caller, params).await?;
    let args = Val::AnyRef(Some(
        host::write_submilli_array_struct(caller, &[])?.to_anyref(),
    ));
    invoke(caller, &token, &args).await
}

/// `object[name]` on a built-in value (a string, array, `Uint8Array`, boxed
/// primitive, constructor, `Map`, `Set`, `RegExp` or Temporal value), as a generic `o[k]`
/// reads it once `T` turns out to be one: an element for a canonical index,
/// or the named property. Methods are cached unbound closures; property calls
/// supply their receiver through the closure ABI. Other names are missing.
pub(super) async fn builtin_property(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    name: &str,
) -> wasmtime::Result<Val> {
    require_receiver(caller, object)?;
    if let Some(value) = super::regex::try_match_metadata(caller, object, name)? {
        return Ok(value);
    }
    if name == "raw"
        && let Some(raw) = super::array::template_raw(caller, object)?
    {
        return Ok(raw);
    }
    if name == "length" && value::is_callable(caller, object)? {
        let original = super::closure::original(caller, *object)?;
        let length = super::closure::read(caller, &original, "function")?.length(caller)?;
        return box_result(caller, Val::F64((length as f64).to_bits()));
    }
    let Some(interface) = receiver_interface(caller, object)? else {
        if value::is_callable(caller, object)? {
            return super::undefined::value(caller);
        }
        return host_property(caller, object, name);
    };
    let indexed = ["String", "Array", "Uint8Array"]
        .iter()
        .any(|kind| crate::mangle::prelude(kind).as_str() == interface);
    let index = super::object::integer_key(&name.encode_utf16().collect::<Vec<_>>());
    match (index, builtin_member(&interface, name)) {
        (Some(index), _) if indexed => {
            read_builtin_element(caller, object, &interface, index).await
        }
        (_, Some(BuiltinMember::Method)) => builtin_method_value(caller, &interface, name),
        (_, Some(BuiltinMember::Property)) => {
            read_builtin_property(caller, object, &interface, name).await
        }
        (_, None) if name == "length" && indexed => {
            read_builtin_property(caller, object, &interface, name).await
        }
        (_, None) => super::undefined::value(caller),
    }
}

/// Host views describe the same fields their registered property getters read.
/// Their backing type identifies the view even through a structural union.
fn host_property(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    name: &str,
) -> wasmtime::Result<Val> {
    let object = super::iterator::as_struct(caller, object, "property receiver")?;
    let properties = crate::stdlib::abi::host_properties(caller, &object)?;
    if properties.is_empty() {
        return Err(host::type_error(format!(
            "Cannot read property '{name}' of this value by name"
        )));
    }
    for &(property, field) in properties {
        crate::runtime::fuel::charge(
            &mut *caller,
            crate::runtime::fuel::SCAN,
            property.len() as u64,
        )?;
        if property == name {
            let value = object.field(&mut *caller, field)?;
            return box_result(caller, value);
        }
    }
    super::undefined::value(caller)
}

/// Native methods are unbound functions shared by all instances of their carrier.
/// The receiver environment is filled by the normal closure-call ABI, so extraction
/// succeeds while an unbound invocation still reports a TypeError.
fn builtin_method_value(
    caller: &mut Caller<'_, StoreData>,
    interface: &str,
    name: &str,
) -> wasmtime::Result<Val> {
    use wasmtime::{Global, GlobalType, Mutability, StructRef, StructRefPre};
    crate::runtime::fuel::charge(
        &mut *caller,
        crate::runtime::fuel::HASH,
        interface.len().saturating_add(name.len()) as u64,
    )?;
    crate::runtime::fuel::charge(
        &mut *caller,
        crate::runtime::fuel::COPY,
        interface.len().saturating_add(name.len()) as u64,
    )?;
    let key = crate::mangle::extend_name(interface, name)
        .as_str()
        .to_owned();
    if let Some(global) = caller.data().builtin_method_values.get(&key).copied() {
        return Ok(global.get(&mut *caller));
    }
    let function = caller
        .data()
        .host_abi
        .as_ref()
        .and_then(|abi| abi.member_functions.get(&key))
        .copied()
        .ok_or_else(|| host::type_error("Native method is unavailable"))?;
    let parameters = builtin_parameters(&key)
        .ok_or_else(|| host::fatal_host_error("native method parameters missing"))?;
    let intr = crate::runtime::intrinsic_types::intrinsic_types(&mut *caller)?;
    let (function_ty, closure_ty) =
        super::iterator::value_closure_type(caller.engine(), &intr, parameters.len())?;
    let tag = Val::AnyRef(Some(
        host::write_submilli_string_struct(caller, &key)?.to_anyref(),
    ));
    crate::runtime::fuel::charge(
        &mut *caller,
        crate::runtime::fuel::ELEM,
        parameters.len() as u64,
    )?;
    let metadata = super::arguments::with_metadata(caller, tag, parameters)?;
    let receiver_ty = super::closure::receiver_type(caller)?;
    let pre = StructRefPre::new(&mut *caller, (*receiver_ty).clone());
    let env = Val::AnyRef(Some(
        StructRef::new(&mut *caller, &pre, &[metadata, Val::null_any_ref()])?.to_anyref(),
    ));
    let is_static = is_static_member(caller, &key)?;
    let invoke = host::host_value_async(&mut *caller, function_ty, move |caller, params| {
        Box::new(invoke_native_method(caller, function, is_static, params))
    });
    let vtable = native_method_vtable(
        caller,
        &intr,
        native_method_length(interface, name, parameters),
    )?;
    let pre = StructRefPre::new(&mut *caller, closure_ty);
    let property_state = super::closure::new_property_state(caller)?;
    let value = Val::AnyRef(Some(
        StructRef::new(
            &mut *caller,
            &pre,
            &[
                vtable,
                Val::FuncRef(Some(invoke)),
                env,
                property_state,
                Val::I64(0),
            ],
        )?
        .to_anyref(),
    ));
    let global = Global::new(
        &mut *caller,
        GlobalType::new(
            ValType::Ref(RefType::new(true, HeapType::Any)),
            Mutability::Const,
        ),
        value,
    )?;
    caller.data_mut().builtin_method_values.insert(key, global);
    Ok(value)
}

/// Public native function lengths are independent of ABI slots and defaults.
/// Core lengths follow the JavaScript intrinsic descriptors (Node 24.14.1).
/// Other host interfaces expose their required positional parameters.
fn native_method_length(interface: &str, name: &str, parameters: &Parameters) -> usize {
    let interface = interface
        .strip_prefix("submilli:prelude#")
        .unwrap_or(interface);
    match (interface, name) {
        ("StringConstructor", "fromCharCode" | "fromCodePoint") => 1,
        ("NumberConstructor", "parseInt") => 2,
        ("DateConstructor", "UTC") => 7,
        ("ObjectConstructor", "assign") => 2,
        (
            "Array",
            "at" | "concat" | "every" | "fill" | "filter" | "find" | "findIndex" | "findLast"
            | "findLastIndex" | "flatMap" | "forEach" | "includes" | "indexOf" | "join"
            | "lastIndexOf" | "map" | "push" | "reduce" | "reduceRight" | "some" | "sort"
            | "toSorted" | "unshift",
        ) => 1,
        ("Array", "copyWithin" | "slice" | "splice" | "toSpliced" | "with") => 2,
        (
            "Array",
            "entries" | "flat" | "keys" | "pop" | "reverse" | "shift" | "toLocaleString"
            | "toReversed" | "toString" | "values",
        ) => 0,
        (
            "String",
            "anchor" | "at" | "charAt" | "charCodeAt" | "codePointAt" | "concat" | "endsWith"
            | "fontcolor" | "fontsize" | "includes" | "indexOf" | "lastIndexOf" | "link"
            | "localeCompare" | "match" | "matchAll" | "padEnd" | "padStart" | "repeat" | "search"
            | "startsWith",
        ) => 1,
        (
            "String",
            "big" | "blink" | "bold" | "fixed" | "isWellFormed" | "italics" | "normalize" | "small"
            | "strike" | "sub" | "sup" | "toLocaleLowerCase" | "toLocaleUpperCase" | "toLowerCase"
            | "toString" | "toUpperCase" | "toWellFormed" | "trim" | "trimEnd" | "trimLeft"
            | "trimRight" | "trimStart" | "valueOf",
        ) => 0,
        ("String", "replace" | "replaceAll" | "slice" | "split" | "substr" | "substring") => 2,
        ("Number", "toExponential" | "toFixed" | "toPrecision" | "toString") => 1,
        ("Number", "toLocaleString" | "valueOf") => 0,
        ("Boolean", "toString" | "valueOf") => 0,
        ("BigInt", "toLocaleString" | "toString" | "valueOf") => 0,
        ("RegExp", "exec" | "test") => 1,
        ("RegExp", "compile") => 2,
        ("RegExp", "toString") => 0,
        (
            "Uint8Array",
            "entries" | "keys" | "reverse" | "toLocaleString" | "toReversed" | "toString"
            | "values",
        ) => 0,
        (
            "Uint8Array",
            "at" | "every" | "fill" | "filter" | "find" | "findIndex" | "findLast"
            | "findLastIndex" | "forEach" | "includes" | "indexOf" | "join" | "lastIndexOf" | "map"
            | "reduce" | "reduceRight" | "set" | "some" | "sort" | "toSorted",
        ) => 1,
        ("Uint8Array", "copyWithin" | "slice" | "subarray" | "with") => 2,
        _ => parameters
            .iter()
            .take_while(|param| param.default.is_none() && !param.rest)
            .count(),
    }
}

/// Field 4 is an i32 public length, distinct from an adapter's original reference.
fn native_method_vtable(
    caller: &mut Caller<'_, StoreData>,
    intr: &crate::runtime::intrinsic_types::IntrinsicTypes,
    arity: usize,
) -> wasmtime::Result<Val> {
    use wasmtime::{FieldType, Finality, Mutability, StorageType, StructRef, StructRefPre};
    let length = i32::try_from(arity).map_err(host::fatal_host_error)?;
    let Val::AnyRef(Some(base)) = host::host_closure_vtable(caller)? else {
        return Err(host::fatal_host_error("closure vtable missing"));
    };
    let base = base.unwrap_struct(&mut *caller)?;
    let mut fields: Vec<_> = intr.vtable.fields().collect();
    fields.push(FieldType::new(
        Mutability::Const,
        StorageType::ValType(ValType::I32),
    ));
    let ty = crate::runtime::gc_singleton::singleton_struct(
        caller.engine(),
        Finality::Final,
        Some(intr.vtable.clone()),
        fields,
    )?;
    let mut values = Vec::new();
    for index in 0..4 {
        values.push(base.field(&mut *caller, index)?);
    }
    values.push(Val::I32(length));
    let pre = StructRefPre::new(&mut *caller, ty);
    Ok(Val::AnyRef(Some(
        StructRef::new(&mut *caller, &pre, &values)?.to_anyref(),
    )))
}

async fn invoke_native_method(
    caller: &mut Caller<'_, StoreData>,
    function: Func,
    is_static: bool,
    params: &[Val],
) -> wasmtime::Result<Val> {
    let Val::AnyRef(Some(env)) = *abi_arg(params, 0)? else {
        return Err(host::fatal_host_error("native method environment missing"));
    };
    let env = env.unwrap_struct(&mut *caller)?;
    let receiver = env.field(&mut *caller, 1)?;
    if !is_static {
        require_receiver(caller, &receiver)?;
    }
    let args = params
        .get(1..)
        .ok_or_else(|| host::fatal_host_error("native method argument layout"))?;
    call_bound_builtin(caller, function, (!is_static).then_some(receiver), args).await
}

/// Element `index` of a string, array or byte array, read with `at`, which
/// reads an element as an index does for every index in range, and
/// `undefined` past the end.
async fn read_builtin_element(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    interface: &str,
    index: u32,
) -> wasmtime::Result<Val> {
    let params = member_params(caller, object, interface, "at")?;
    let token = lookup(caller, &params).await?;
    let argument = box_result(caller, Val::F64(f64::from(index).to_bits()))?;
    let args = Val::AnyRef(Some(
        host::write_submilli_array_struct(caller, &[argument])?.to_anyref(),
    ));
    invoke(caller, &token, &args).await
}

async fn read_builtin_property(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    interface: &str,
    name: &str,
) -> wasmtime::Result<Val> {
    let key_len = interface.len().saturating_add(name.len()).saturating_add(1) as u64;
    crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::COPY, key_len)?;
    crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::HASH, key_len)?;
    let key = crate::mangle::extend_name(interface, name);
    if let Some(global) = caller
        .data()
        .host_abi
        .as_ref()
        .and_then(|abi| abi.member_constants.get(key.as_str()))
        .copied()
    {
        let value = global.get(&mut *caller);
        return box_result(caller, value);
    }
    let params = member_params(caller, object, interface, name)?;
    property(caller, &params).await
}

/// The receiver, member name and interface a member lookup takes.
fn member_params(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    interface: &str,
    name: &str,
) -> wasmtime::Result<[Val; 3]> {
    let name = Val::AnyRef(Some(
        host::write_submilli_string_struct(caller, name)?.to_anyref(),
    ));
    let interface = Val::AnyRef(Some(
        host::write_submilli_string_struct(caller, interface)?.to_anyref(),
    ));
    Ok([*object, name, interface])
}

#[derive(Clone, Copy)]
enum BuiltinMember {
    Method,
    Property,
}

/// How the prelude interface `interface` (a mangled name) declares `name`.
fn builtin_member(interface: &str, name: &str) -> Option<BuiltinMember> {
    builtin_members().get(interface)?.members.get(name).copied()
}

/// Presence checks inspect declarations without reading a property or binding a method.
pub(super) fn has_builtin_member(
    caller: &mut Caller<'_, StoreData>,
    interface: &str,
    key: &[u16],
) -> wasmtime::Result<bool> {
    let Some(members) = builtin_members().get(interface) else {
        return Ok(false);
    };
    for name in members.members.keys() {
        crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::SCAN, name.len() as u64)?;
        if name.encode_utf16().eq(key.iter().copied()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Static host functions omit the receiver from their ABI.
fn is_static_member(caller: &mut Caller<'_, StoreData>, key: &str) -> wasmtime::Result<bool> {
    crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::SCAN, key.len() as u64)?;
    crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::HASH, key.len() as u64)?;
    Ok(key
        .rsplit_once('#')
        .and_then(|(interface, _)| builtin_members().get(interface))
        .is_some_and(|declaration| declaration.is_static))
}

struct BuiltinMembers {
    is_static: bool,
    members: BTreeMap<String, BuiltinMember>,
}

fn builtin_members() -> &'static HashMap<String, BuiltinMembers> {
    static MEMBERS: LazyLock<HashMap<String, BuiltinMembers>> = LazyLock::new(|| {
        let mut members = HashMap::new();
        for symbol in prelude_types() {
            let crate::TypeKind::Interface {
                methods,
                properties,
                dispatch,
                ..
            } = &symbol.kind
            else {
                continue;
            };
            let declaration = members
                .entry(symbol.mangled_name.as_str().to_owned())
                .or_insert_with(|| BuiltinMembers {
                    is_static: *dispatch == crate::Dispatch::Static,
                    members: BTreeMap::new(),
                });
            let entry = &mut declaration.members;
            entry.extend(
                properties
                    .keys()
                    .map(|name| (name.clone(), BuiltinMember::Property)),
            );
            entry.extend(
                methods
                    .keys()
                    .map(|name| (name.clone(), BuiltinMember::Method)),
            );
        }
        members
    });
    &MEMBERS
}

fn prelude_types() -> Vec<&'static crate::TypeSymbol> {
    fn add_namespace_types<'a>(
        namespace: &'a crate::NamespaceSymbol,
        types: &mut Vec<&'a crate::TypeSymbol>,
    ) {
        types.extend(namespace.types.values());
        for nested in namespace.namespaces.values() {
            add_namespace_types(nested, types);
        }
    }

    let (prelude, _, _) = super::declaration::cached_runtime_package_declarations();
    let mut types = Vec::new();
    for package in prelude {
        types.extend(package.types.values());
        for namespace in package.namespaces.values() {
            add_namespace_types(namespace, &mut types);
        }
    }
    types
}

fn require_receiver(caller: &mut Caller<'_, StoreData>, value: &Val) -> wasmtime::Result<()> {
    if super::undefined::is_nullish(caller, value)? {
        return Err(host::type_error(
            "Cannot read property of null or undefined",
        ));
    }
    Ok(())
}

fn receiver_interface(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
) -> wasmtime::Result<Option<String>> {
    let Val::AnyRef(Some(reference)) = value else {
        return Ok(None);
    };
    let Some(object) = reference.as_struct(&mut *caller)? else {
        return Ok(None);
    };
    let intr = intrinsic_types(&mut *caller)?;
    if let Some(interface) = super::object::static_interface(caller, &object)? {
        return Ok(Some(interface));
    }
    for (ty, name) in [
        (&intr.string, "String"),
        (&intr.boxed_number, "Number"),
        (&intr.boxed_boolean, "Boolean"),
        (&intr.array, "Array"),
        (&intr.uint8_array, "Uint8Array"),
        (&intr.bigint, "BigInt"),
    ] {
        if object.matches_ty(&*caller, ty)? {
            return Ok(Some(crate::mangle::prelude(name).as_str().to_owned()));
        }
    }
    if object.matches_ty(&*caller, &intr.object_shape)? {
        return Ok(Some(crate::mangle::prelude("Object").as_str().to_owned()));
    }
    Ok(None)
}

fn box_boolean(
    caller: &mut Caller<'_, StoreData>,
    value: bool,
) -> wasmtime::Result<wasmtime::Rooted<wasmtime::StructRef>> {
    let ty = intrinsic_types(&mut *caller)?.boxed_boolean.clone();
    let vtable = host::host_boxed_boolean_vtable(caller)?;
    let pre = wasmtime::StructRefPre::new(&mut *caller, ty);
    wasmtime::StructRef::new(&mut *caller, &pre, &[vtable, Val::I32(value as i32)])
}

fn fits_slot(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
    ty: &ValType,
) -> wasmtime::Result<bool> {
    Ok(match (value, ty) {
        (Val::F64(_), ValType::F64) | (Val::I32(_), ValType::I32) => true,
        (Val::AnyRef(None), ValType::Ref(ty)) => ty.is_nullable(),
        (Val::AnyRef(Some(value)), ValType::Ref(ty)) => match ty.heap_type() {
            HeapType::ConcreteStruct(ty) => match value.as_struct(&mut *caller)? {
                Some(value) => value.matches_ty(&*caller, ty)?,
                None => false,
            },
            _ => false,
        },
        _ => false,
    })
}
