//! Apply defaults and rest packing after a dynamic call resolves its target.
use super::member::box_result;
use crate::runtime::fuel;
use crate::runtime::intrinsic_types::intrinsic_types;
use crate::{
    DefaultValue,
    runtime::{StoreData, host},
};
use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use wasmtime::{
    Caller, FieldType, Finality, HeapType, RefType, StorageType, StructType, Val, ValType,
};

pub(super) type Parameters = Vec<crate::codegen::call_arguments::CallParam>;

/// The parsed metadata of every function the run called dynamically. A program
/// has a fixed number of metadata texts, but wraps each closure it creates, and
/// each instance's methods, in a new struct. Wrappers of one text share its parse.
#[derive(Default)]
pub(crate) struct ParameterCache {
    next: i64,
    entries: HashMap<i64, Arc<CachedParameters>>,
    ids: HashMap<String, i64>,
}

pub(crate) struct CachedParameters {
    parameters: Parameters,
    _bytes: ParameterBytes,
}
impl std::ops::Deref for CachedParameters {
    type Target = Parameters;
    fn deref(&self) -> &Parameters {
        &self.parameters
    }
}

struct ParameterBytes {
    counter: Arc<AtomicU64>,
    bytes: u64,
}
impl Drop for ParameterBytes {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub(crate) fn metadata_type(
    ctx: &mut impl wasmtime::AsContextMut<Data = StoreData>,
) -> wasmtime::Result<Arc<StructType>> {
    if let Some(ty) = &ctx.as_context().data().call_metadata_type {
        return Ok(Arc::clone(ty));
    }
    let string = intrinsic_types(&mut *ctx)?.string.clone();
    let ty = Arc::new(build_metadata_type(ctx.as_context().engine(), string)?);
    ctx.as_context_mut().data_mut().call_metadata_type = Some(Arc::clone(&ty));
    Ok(ty)
}

fn build_metadata_type(
    engine: &wasmtime::Engine,
    string: StructType,
) -> wasmtime::Result<StructType> {
    crate::runtime::gc_singleton::singleton_struct(
        engine,
        Finality::Final,
        None,
        vec![
            FieldType::new(
                wasmtime::Mutability::Const,
                StorageType::ValType(ValType::Ref(RefType::new(true, HeapType::Any))),
            ),
            FieldType::new(
                wasmtime::Mutability::Const,
                StorageType::ValType(ValType::Ref(RefType::new(
                    false,
                    HeapType::ConcreteStruct(string),
                ))),
            ),
            FieldType::new(
                wasmtime::Mutability::Var,
                StorageType::ValType(ValType::I64),
            ),
            FieldType::new(
                wasmtime::Mutability::Const,
                StorageType::ValType(ValType::I32),
            ),
        ],
    )
}

/// `env` wrapped with the argument metadata of `parameters`, as codegen wraps
/// the environment of a function with defaults, a rest parameter, or trailing
/// parameters whose type accepts `undefined` (`codegen::call_arguments::wrap`).
/// Without any of those, `env` is returned as it is.
pub(super) fn with_metadata(
    caller: &mut Caller<'_, StoreData>,
    env: Val,
    parameters: &Parameters,
) -> wasmtime::Result<Val> {
    let Some(text) = crate::codegen::call_arguments::metadata(parameters.iter().cloned()) else {
        return Ok(env);
    };
    let text = host::write_submilli_string_struct(caller, &text)?;
    let ty = metadata_type(caller)?;
    let pre = wasmtime::StructRefPre::new(&mut *caller, (*ty).clone());
    let wrapped = wasmtime::StructRef::new(
        &mut *caller,
        &pre,
        &[
            env,
            Val::AnyRef(Some(text.to_anyref())),
            Val::I64(0),
            Val::I32(crate::codegen::call_arguments::ends_in_rest(parameters)),
        ],
    )?;
    Ok(Val::AnyRef(Some(wrapped.to_anyref())))
}

pub(crate) fn metadata(
    caller: &mut Caller<'_, StoreData>,
    env: &Val,
) -> wasmtime::Result<Option<Arc<CachedParameters>>> {
    let mut env = *env;
    let mut adapters = 0;
    let object = loop {
        let Val::AnyRef(Some(reference)) = env else {
            return Ok(None);
        };
        let Some(object) = reference.as_struct(&mut *caller)? else {
            return Ok(None);
        };
        let receiver_type = super::closure::receiver_type(caller)?;
        if !object.matches_ty(&*caller, &receiver_type)? {
            break object;
        }
        if adapters == 128 {
            return Err(host::range_error(
                "Call metadata receiver nesting limit exceeded",
            ));
        }
        fuel::charge(&mut *caller, fuel::ELEM, 1)?;
        adapters += 1;
        env = object.field(&mut *caller, 0)?;
    };
    let metadata_type = metadata_type(caller)?;
    if !object.matches_ty(&*caller, &metadata_type)? {
        return Ok(None);
    }
    let Val::I64(id) = object.field(&mut *caller, 2)? else {
        return Err(host::fatal_host_error("Invalid call metadata cache ID"));
    };
    if id != 0 {
        return cached_parameters(caller, id).map(Some);
    }
    let encoded = object.field(&mut *caller, 1)?;
    let string = super::iterator::as_struct(caller, &encoded, "call parameters")
        .map_err(host::fatal_host_error)?;
    let raw = match string.field(&mut *caller, 1)? {
        Val::AnyRef(Some(raw)) => raw.unwrap_array(&mut *caller)?,
        _ => return Err(host::fatal_host_error("Invalid call metadata string")),
    };
    let units = raw.len(&mut *caller)? as u64;
    // JSON strings and enum/default records are compiler-produced. Admit
    // retained parameter data and transient decoding before either allocation.
    let bytes = units
        .checked_mul(32)
        .and_then(|size| size.checked_add(512))
        .ok_or_else(|| host::fatal_host_error("Call metadata size overflow"))?;
    let limits = &caller.data().tenant_limits;
    limits.charge_host_bytes(bytes)?;
    let reservation = ParameterBytes {
        counter: limits.host_attached_counter(),
        bytes,
    };
    let encoded = host::read_string_arg(caller, &encoded, "call parameters")?;
    if let Some(&id) = caller.data().parameter_cache.ids.get(&encoded) {
        object.set_field(&mut *caller, 2, Val::I64(id))?;
        return cached_parameters(caller, id).map(Some);
    }
    fuel::charge(&mut *caller, fuel::PARSE, units)?;
    let parameters: Parameters = serde_json::from_str(&encoded).map_err(host::fatal_host_error)?;
    let cached = Arc::new(CachedParameters {
        parameters,
        _bytes: reservation,
    });
    let cache = &mut caller.data_mut().parameter_cache;
    let id = cache
        .next
        .checked_add(1)
        .ok_or_else(|| host::fatal_host_error("Call metadata IDs exhausted"))?;
    cache
        .entries
        .try_reserve(1)
        .map_err(host::fatal_host_error)?;
    cache.ids.try_reserve(1).map_err(host::fatal_host_error)?;
    object.set_field(&mut *caller, 2, Val::I64(id))?;
    let cache = &mut caller.data_mut().parameter_cache;
    cache.next = id;
    cache.entries.insert(id, Arc::clone(&cached));
    cache.ids.insert(encoded, id);
    Ok(Some(cached))
}

fn cached_parameters(
    caller: &Caller<'_, StoreData>,
    id: i64,
) -> wasmtime::Result<Arc<CachedParameters>> {
    caller
        .data()
        .parameter_cache
        .entries
        .get(&id)
        .cloned()
        .ok_or_else(|| host::fatal_host_error("Missing cached call metadata"))
}

pub(super) fn bind(
    caller: &mut Caller<'_, StoreData>,
    params: &Parameters,
    args: &[Val],
) -> wasmtime::Result<Vec<Val>> {
    let mut bound = Vec::new();
    bound
        .try_reserve_exact(params.len())
        .map_err(host::fatal_host_error)?;
    for (index, param) in params.iter().enumerate() {
        let value = if param.rest {
            Val::AnyRef(Some(
                host::write_submilli_array_struct(caller, args.get(index..).unwrap_or_default())?
                    .to_anyref(),
            ))
        } else {
            let replaces_undefined = param
                .default
                .as_ref()
                .is_some_and(DefaultValue::replaces_undefined);
            match args.get(index) {
                Some(value)
                    if !replaces_undefined || !super::undefined::is_undefined(caller, value)? =>
                {
                    *value
                }
                Some(_) => match &param.default {
                    Some(DefaultValue::OmittedNumber { undefined, .. }) => {
                        box_result(caller, Val::F64(undefined.to_bits()))?
                    }
                    _ => default_value(caller, param.default.as_ref())?,
                },
                None => default_value(caller, param.default.as_ref())?,
            }
        };
        bound.push(value);
    }
    Ok(bound)
}

fn default_value(
    caller: &mut Caller<'_, StoreData>,
    default: Option<&DefaultValue>,
) -> wasmtime::Result<Val> {
    match default {
        Some(DefaultValue::Number(value) | DefaultValue::OmittedNumber { omitted: value, .. }) => {
            box_result(caller, Val::F64(value.to_bits()))
        }
        Some(DefaultValue::Boolean(value)) => box_result(caller, Val::I32(*value as i32)),
        Some(DefaultValue::String(value) | DefaultValue::OmittedString(value)) => Ok(Val::AnyRef(
            Some(host::write_submilli_string_struct(caller, value)?.to_anyref()),
        )),
        Some(DefaultValue::EmptyArray) => Ok(Val::AnyRef(Some(
            host::write_submilli_array_struct(caller, &[])?.to_anyref(),
        ))),
        Some(DefaultValue::EmptyObject) => empty_object(caller),
        Some(DefaultValue::EnumVariant { value, .. }) => match value {
            crate::EnumVariantValue::Number(value) => box_result(caller, Val::F64(value.to_bits())),
            crate::EnumVariantValue::String(value) => Ok(Val::AnyRef(Some(
                host::write_submilli_string_struct(caller, value)?.to_anyref(),
            ))),
        },
        Some(DefaultValue::GlobalConst(name)) => match caller.get_export(name.as_str()) {
            Some(wasmtime::Extern::Global(global)) => {
                let value = global.get(&mut *caller);
                box_result(caller, value)
            }
            _ => Err(host::fatal_host_error(
                "Default argument constant is unavailable",
            )),
        },
        Some(DefaultValue::Null) => Ok(Val::null_any_ref()),
        None | Some(DefaultValue::Undefined) => super::undefined::value(caller),
    }
}

fn empty_object(caller: &mut Caller<'_, StoreData>) -> wasmtime::Result<Val> {
    let intr = intrinsic_types(&mut *caller)?;
    let names = wasmtime::ArrayRefPre::new(&mut *caller, intr.field_names.clone());
    let fields = wasmtime::ArrayRefPre::new(&mut *caller, intr.object_fields.clone());
    let object = wasmtime::StructRefPre::new(&mut *caller, intr.object_shape.clone());
    let names = wasmtime::ArrayRef::new_fixed(&mut *caller, &names, &[])?;
    let fields = wasmtime::ArrayRef::new_fixed(&mut *caller, &fields, &[])?;
    let vtable = host::host_object_vtable(caller)?;
    Ok(Val::AnyRef(Some(
        wasmtime::StructRef::new(
            &mut *caller,
            &object,
            &[
                vtable,
                Val::AnyRef(Some(names.to_anyref())),
                Val::AnyRef(Some(fields.to_anyref())),
                Val::AnyRef(None),
            ],
        )?
        .to_anyref(),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RuntimeConfig, Vfs, install_runtime_async};
    use wasmtime::{Func, FuncType, Linker, StructRef, StructRefPre};

    #[tokio::test]
    async fn unavailable_default_constant_is_fatal_and_store_remains_usable() {
        let config = RuntimeConfig::default();
        let engine = config.engine().unwrap();
        let mut store = config
            .store_async(&engine, StoreData::with_vfs("test-run".into(), Vfs::none()))
            .unwrap();
        let mut linker = Linker::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .unwrap();
        let name = crate::mangle::host("test:arguments", "default");
        host::register_host_fn(
            &mut linker,
            "test:arguments",
            name.clone(),
            FuncType::new(&engine, [ValType::I32], [ValType::ANYREF]),
            |caller, args, results| {
                let default = if args[0].i32() == Some(0) {
                    DefaultValue::GlobalConst(crate::mangle::host(
                        "test:arguments",
                        "missing_default_export",
                    ))
                } else {
                    DefaultValue::Null
                };
                results[0] = default_value(caller, Some(&default))?;
                Ok(())
            },
        )
        .unwrap();
        let wasmtime::Extern::Func(probe) = linker
            .get(&mut store, "test:arguments", name.as_str())
            .unwrap()
        else {
            panic!("default probe is not a function");
        };
        let mut result = [Val::null_any_ref()];
        let error = probe
            .call_async(&mut store, &[Val::I32(0)], &mut result)
            .await
            .unwrap_err();
        assert!(error.is::<host::FatalHostError>(), "{error:#}");
        assert!(
            error
                .to_string()
                .contains("Default argument constant is unavailable")
        );
        probe
            .call_async(&mut store, &[Val::I32(1)], &mut result)
            .await
            .unwrap();
        assert!(matches!(result[0], Val::AnyRef(None)));
    }

    /// Each instance of a class wraps its methods anew, with the class's one
    /// metadata text.
    #[tokio::test]
    async fn wrappers_with_one_metadata_text_share_its_parse() {
        let config = RuntimeConfig::default();
        let engine = config.engine().unwrap();
        let mut store = config
            .store_async(&engine, StoreData::with_vfs("test-run".into(), Vfs::none()))
            .unwrap();
        let mut linker = Linker::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .unwrap();
        let probe = Func::new(
            &mut store,
            FuncType::new(&engine, [], []),
            |mut caller, _, _| {
                let parameters = |default: &str| {
                    vec![crate::codegen::call_arguments::CallParam {
                        default: Some(DefaultValue::String(default.into())),
                        rest: false,
                        accepts_undefined: false,
                    }]
                };
                let wrap = |caller: &mut Caller<'_, StoreData>, default: &str| {
                    with_metadata(caller, Val::null_any_ref(), &parameters(default))
                };
                let attached = caller.data().tenant_limits.host_attached_counter();
                let first = wrap(&mut caller, "a")?;
                let parsed = metadata(&mut caller, &first)?.unwrap();
                let charged = attached.load(Ordering::Relaxed);
                for _ in 0..100 {
                    let next = wrap(&mut caller, "a")?;
                    for _ in 0..2 {
                        let shared = metadata(&mut caller, &next)?.unwrap();
                        assert!(Arc::ptr_eq(&parsed, &shared));
                    }
                }
                assert_eq!(caller.data().parameter_cache.entries.len(), 1);
                assert_eq!(attached.load(Ordering::Relaxed), charged);

                let other = wrap(&mut caller, "b")?;
                let other = metadata(&mut caller, &other)?.unwrap();
                assert!(!Arc::ptr_eq(&parsed, &other));
                assert_eq!(caller.data().parameter_cache.entries.len(), 2);
                Ok(())
            },
        );
        probe.call_async(&mut store, &[], &mut []).await.unwrap();
    }

    #[tokio::test]
    async fn parsed_metadata_is_reused_when_calls_and_input_double() {
        let config = RuntimeConfig::default();
        let engine = config.engine().unwrap();
        let mut store = config
            .store_async(&engine, StoreData::with_vfs("test-run".into(), Vfs::none()))
            .unwrap();
        let mut linker = Linker::new(&engine);
        install_runtime_async(&mut linker, &mut store)
            .await
            .unwrap();
        let costs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let measured = Arc::clone(&costs);
        let probe = Func::new(
            &mut store,
            FuncType::new(&engine, [ValType::I32], []),
            move |mut caller, args, _| {
                let count = args[0].i32().unwrap() as usize;
                let encoded =
                    serde_json::to_string(&vec![crate::codegen::call_arguments::CallParam {
                        default: Some(DefaultValue::String("x".repeat(count * 32))),
                        rest: false,
                        accepts_undefined: false,
                    }])
                    .unwrap();
                let string = host::write_submilli_string_struct(&mut caller, &encoded)?;
                let ty = metadata_type(&mut caller)?;
                let pre = StructRefPre::new(&mut caller, (*ty).clone());
                let wrapper = StructRef::new(
                    &mut caller,
                    &pre,
                    &[
                        Val::null_any_ref(),
                        Val::AnyRef(Some(string.to_anyref())),
                        Val::I64(0),
                        Val::I32(0),
                    ],
                )?;
                let env = Val::AnyRef(Some(wrapper.to_anyref()));
                let before = caller.data().host_fuel;
                let time = std::time::Instant::now();
                for _ in 0..count {
                    assert_eq!(metadata(&mut caller, &env)?.unwrap().len(), 1);
                }
                let work = caller.data().host_fuel - before;
                eprintln!(
                    "metadata calls/units {count}: {work} fuel/{:?}",
                    time.elapsed()
                );
                measured.lock().unwrap().push(work);
                let defaults = vec![
                    crate::codegen::call_arguments::CallParam {
                        default: Some(DefaultValue::EmptyArray),
                        rest: false,
                        accepts_undefined: false,
                    },
                    crate::codegen::call_arguments::CallParam {
                        default: Some(DefaultValue::EmptyObject),
                        rest: false,
                        accepts_undefined: false,
                    },
                ];
                let first = bind(&mut caller, &defaults, &[])?;
                let second = bind(&mut caller, &defaults, &[])?;
                for (first, second) in first.iter().zip(&second) {
                    let Val::AnyRef(Some(first)) = first else {
                        panic!("missing default object")
                    };
                    let Val::AnyRef(Some(second)) = second else {
                        panic!("missing second default object")
                    };
                    assert!(!wasmtime::Rooted::ref_eq(&caller, first, second)?);
                }
                wrapper.set_field(&mut caller, 2, Val::I64(-1))?;
                let Err(error) = metadata(&mut caller, &env) else {
                    panic!("accepted missing metadata cache ID");
                };
                assert!(error.to_string().contains("Missing cached call metadata"));
                wrapper.set_field(&mut caller, 2, Val::I64(0))?;
                assert_eq!(metadata(&mut caller, &env)?.unwrap().len(), 1);
                Ok(())
            },
        );
        for count in [128, 256] {
            probe
                .call_async(&mut store, &[Val::I32(count)], &mut [])
                .await
                .unwrap();
        }
        let costs = costs.lock().unwrap();
        assert!(costs[1] < costs[0] * 5 / 2);
        for (actual, old) in costs.iter().zip([593_152, 2_365_952]) {
            assert!(*actual < old / 2);
        }
    }
}
