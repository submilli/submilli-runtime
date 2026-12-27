//! Runtime string-key operations on the shared object carrier.
use wasmtime::{Caller, FuncType, HeapType, Linker, RefType, Val, ValType};

use super::{
    ctor_key, field_array, field_is_present, field_is_private, is_accessor_slot, is_method_slot,
    is_protocol_slot, shape_arrays,
};
use crate::codegen::field_names::{GET_FIELD, GET_REQUIRED_FIELD};
use crate::runtime::StoreData;
use crate::runtime::fuel;
use crate::runtime::host::{register_host_fn, register_host_fn_async, write_submilli_array_struct};
use crate::runtime::prelude::collection::FIELD_NAME;
use crate::runtime::prelude::index::missing_property_message;
use crate::runtime::prelude::keep::KeptValues;
use crate::runtime::prelude::vtable::read_string_units;
use crate::runtime::prelude::{MODULE_NAME, declare_method};
use crate::{PackageDeclaration, Param, Type};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Visibility {
    PublicOnly,
    IncludePrivate,
}

impl Visibility {
    fn public_only(self) -> bool {
        matches!(self, Self::PublicOnly)
    }
}

struct Property {
    slot: u32,
    name: Val,
    value: Val,
}

fn find(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    key: &[u16],
    accessor: bool,
    visibility: Visibility,
) -> wasmtime::Result<Option<Property>> {
    let Some((names, values)) = shape_arrays(caller, object)? else {
        return Err(crate::runtime::host::throw_host_error(
            caller,
            crate::runtime::host::type_error("property receiver must be an object"),
        ));
    };
    let object = super::super::iterator::as_struct(caller, object, "property receiver")?;
    let Some(slot) =
        super::index::lookup(caller, &object, key, accessor, visibility.public_only())?
    else {
        return Ok(None);
    };
    Ok(Some(Property {
        slot,
        name: names.get(&mut *caller, slot)?,
        value: values.get(&mut *caller, slot)?,
    }))
}

fn accessor_key(prefix: &str, key: &[u16]) -> wasmtime::Result<Vec<u16>> {
    let capacity = key
        .len()
        .checked_add(prefix.len())
        .ok_or_else(|| crate::runtime::host::fatal_host_error("property key size overflow"))?;
    let mut result = Vec::new();
    result
        .try_reserve_exact(capacity)
        .map_err(crate::runtime::host::fatal_host_error)?;
    result.extend(prefix.encode_utf16());
    result.extend_from_slice(key);
    Ok(result)
}

pub(super) async fn get(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    name: &Val,
) -> wasmtime::Result<Val> {
    get_property(caller, object, name, Visibility::PublicOnly).await
}

/// [`get`], but throws `MissingValueError` for a property a spread's type
/// promises and its copy lacks ([`field_names::PROMISED`](crate::codegen::field_names::PROMISED)).
async fn get_required(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    name: &Val,
) -> wasmtime::Result<Val> {
    let value = get(caller, object, name).await?;
    if !super::super::undefined::is_undefined(caller, &value)?
        || shape_arrays(caller, object)?.is_none()
    {
        return Ok(value);
    }
    // A getter may have run, so this check settles its fuel.
    fuel::settle_result(caller, |caller| {
        let key = read_string_units(caller, name, FIELD_NAME)?;
        if let Some(property) = find(caller, object, &key, false, Visibility::PublicOnly)?
            && !field_is_present(caller, &property.name, &property.value)?
            && super::field_is_promised(caller, &property.name)?
        {
            let key = String::from_utf16_lossy(&key);
            return Err(crate::runtime::host::missing_value_error(
                missing_property_message(&key),
            ));
        }
        Ok(value)
    })
}

pub(super) async fn get_property(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    name: &Val,
    visibility: Visibility,
) -> wasmtime::Result<Val> {
    let key = read_string_units(caller, name, FIELD_NAME)?;
    // A generic `o[k]` whose `T` is a string, array or other built-in value.
    if shape_arrays(caller, object)?.is_none() {
        let name = String::from_utf16_lossy(&key);
        return super::super::member::builtin_property(caller, object, &name)
            .await
            .map_err(|error| crate::runtime::host::throw_host_error(caller, error));
    }
    if let Some(property) = find(caller, object, &key, false, visibility)?
        && field_is_present(caller, &property.name, &property.value)?
    {
        let mut had_effect = false;
        return checked_data_value(
            caller,
            object,
            property.slot,
            property.value,
            &mut had_effect,
        )
        .await;
    }
    if let Some(property) = find(
        caller,
        object,
        &accessor_key("get ", &key)?,
        true,
        visibility,
    )? {
        return super::super::closure::read(caller, &property.value, "property getter")?
            .call_with_receiver(caller, *object, &[])
            .await;
    }
    if key.iter().copied().eq("length".encode_utf16())
        && super::super::value::is_callable(caller, object)?
    {
        return super::super::member::builtin_property(caller, object, "length").await;
    }
    super::super::undefined::value(caller)
}

/// Hidden payload rows retain concrete class validators across structural views.
/// Insertion preserves one guard per named slot plus the row's generic context
/// (whose environment array also carries `(field_name, guard_closure)` pairs for
/// abstract narrowed properties declared on that class).
async fn checked_data_value(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    slot: u32,
    mut value: Val,
    had_effect: &mut bool,
) -> wasmtime::Result<Val> {
    let Some((names, fields)) = shape_arrays(caller, object)? else {
        return Err(crate::runtime::host::fatal_host_error(
            "internal error: class field guard lost its object carrier",
        ));
    };
    let named_len = names.len(&mut *caller)?;
    let total = fields.len(&mut *caller)?;
    let width = named_len.checked_add(1).ok_or_else(|| {
        crate::runtime::host::fatal_host_error("class field guard row width overflow")
    })?;
    let hidden = total.checked_sub(named_len).ok_or_else(|| {
        crate::runtime::host::fatal_host_error("class field payload is shorter than its names")
    })?;
    if slot >= named_len || hidden % width != 0 {
        return Err(crate::runtime::host::fatal_host_error(
            "malformed class field guard rows",
        ));
    }
    if hidden == 0 {
        return Ok(value);
    }
    charge_or_settle_elem(caller, u64::from(hidden / width), *had_effect)?;
    let mut slot_key: Option<Vec<u16>> = None;
    for row in (named_len..total).step_by(width as usize) {
        let guard = fields.get(&mut *caller, row + slot)?;
        if !matches!(guard, Val::AnyRef(None)) {
            *had_effect = true;
            value = super::super::closure::read(caller, &guard, "class field guard")?
                .call(caller, &[value])
                .await?;
        }
        let ctx_val = fields.get(&mut *caller, row + named_len)?;
        value = check_row_abstract_guards(
            caller,
            &names,
            slot,
            &ctx_val,
            &mut slot_key,
            value,
            had_effect,
        )
        .await?;
    }
    Ok(value)
}

async fn check_row_abstract_guards(
    caller: &mut Caller<'_, StoreData>,
    names: &wasmtime::Rooted<wasmtime::ArrayRef>,
    slot: u32,
    ctx_val: &Val,
    slot_key: &mut Option<Vec<u16>>,
    mut value: Val,
    had_effect: &mut bool,
) -> wasmtime::Result<Val> {
    if matches!(ctx_val, Val::AnyRef(None)) {
        return Ok(value);
    }
    let env_val = super::super::closure::read(caller, ctx_val, "class context")?.env();
    let Val::AnyRef(Some(env_ref)) = env_val else {
        return Ok(value);
    };
    let Some(env) = env_ref.as_array(&mut *caller)? else {
        return Ok(value);
    };
    let env_len = env.len(&mut *caller)?;
    charge_or_settle_elem(caller, u64::from(env_len), *had_effect)?;
    let intr = super::intrinsic_types(&mut *caller)?;
    let mut idx = 0;
    while idx < env_len.saturating_sub(1) {
        let entry = env.get(&mut *caller, idx)?;
        if !super::super::collection::is_a(caller, &entry, &intr.string)? {
            idx += 1;
            continue;
        }
        let target_key = if let Some(key) = slot_key.as_ref() {
            key.as_slice()
        } else {
            let slot_name = names.get(&mut *caller, slot)?;
            let units = read_name_units(caller, &slot_name, *had_effect)?;
            slot_key.insert(units).as_slice()
        };
        if read_name_units(caller, &entry, *had_effect)?.as_slice() == target_key {
            let abs_guard = env.get(&mut *caller, idx + 1)?;
            if !matches!(abs_guard, Val::AnyRef(None)) {
                *had_effect = true;
                value = super::super::closure::read(caller, &abs_guard, "class field guard")?
                    .call(caller, &[value])
                    .await?;
            }
        }
        idx += 2;
    }
    Ok(value)
}

fn charge_or_settle_elem(
    caller: &mut Caller<'_, StoreData>,
    count: u64,
    had_effect: bool,
) -> wasmtime::Result<()> {
    if had_effect {
        fuel::settle(&mut *caller, fuel::ELEM, count)
    } else {
        fuel::charge(&mut *caller, fuel::ELEM, count)
    }
}

fn read_name_units(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
    had_effect: bool,
) -> wasmtime::Result<Vec<u16>> {
    if had_effect {
        fuel::settle_result(caller, |caller| read_string_units(caller, name, FIELD_NAME))
    } else {
        read_string_units(caller, name, FIELD_NAME)
    }
}

pub(super) async fn set(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    name: &Val,
    value: &Val,
) -> wasmtime::Result<()> {
    set_property(caller, object, name, value, Visibility::PublicOnly).await
}

pub(super) async fn set_property(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    name: &Val,
    value: &Val,
    visibility: Visibility,
) -> wasmtime::Result<()> {
    let key = read_string_units(caller, name, FIELD_NAME)?;
    if shape_arrays(caller, object)?.is_none() {
        return set_builtin_property(caller, object, &key, value).await;
    }
    let obj_struct = super::super::iterator::as_struct(caller, object, "property receiver")?;
    let incoming_method = super::is_method_slot(caller, name)?;
    let own_data =
        super::index::lookup_writable_data(caller, &obj_struct, &key, visibility.public_only())?;
    if let Some((slot, true)) = own_data {
        return write_own_slot(caller, &obj_struct, slot, value);
    }
    if let Some(property) = find(
        caller,
        object,
        &accessor_key("set ", &key)?,
        true,
        visibility,
    )? {
        super::super::closure::read(caller, &property.value, "property setter")?
            .call_with_receiver(caller, *object, &[*value])
            .await?;
        return Ok(());
    }
    if find(
        caller,
        object,
        &accessor_key("get ", &key)?,
        true,
        visibility,
    )?
    .is_some()
    {
        return Err(crate::runtime::host::throw_host_error(
            caller,
            crate::runtime::host::type_error("cannot write a getter-only property"),
        ));
    }
    // Own fields and setters were written above. Every write below adds a
    // property or replaces a method, which a built-in object may refuse.
    if let Some(built_in) = super::built_in(caller, object)? {
        // A method `Object.assign` copies from a class instance is a
        // prototype member, which JavaScript does not copy: one over a
        // built-in's method, or onto `console`, is skipped.
        if incoming_method
            && (matches!(built_in, super::BuiltIn::Console)
                || super::names_method(caller, object, &key)?)
        {
            return Ok(());
        }
        super::refuse_built_in_write(caller, built_in, object, &key)?;
    }
    // A method-marked key copied by `Object.assign` must not resurrect an
    // absent/deleted own data slot into a present enumerable property.
    if !incoming_method && let Some((slot, false)) = own_data {
        return write_own_slot(caller, &obj_struct, slot, value);
    }
    if let Some(property) = find(caller, object, &key, false, visibility)? {
        if super::is_protocol_slot(caller, &property.name)? {
            // Allocate the shadow marker before publishing either part of the write.
            // It retains the inherited member for a later deletion of the own field.
            let shadow = super::protocol::shadow(caller, &property.name, &property.value)?;
            let values = field_array(caller, &obj_struct, 2)?;
            let names = field_array(caller, &obj_struct, 1)?;
            values.set(&mut *caller, property.slot, *value)?;
            names.set(&mut *caller, property.slot, shadow)?;
            return Ok(());
        }
        // `Object.assign` copies a source method slot using its method-marked
        // name so a target method slot is updated in place; ordinary property
        // writes pass an unmarked string and fall through to `insert_field` so
        // they create an own data property without mutating the prototype slot.
        if super::is_method_slot(caller, &property.name)? && incoming_method {
            let values = field_array(caller, &obj_struct, 2)?;
            values.set(&mut *caller, property.slot, *value)?;
            return Ok(());
        }
    }
    super::insert_field(caller, object, name, value)
}

fn write_own_slot(
    caller: &mut Caller<'_, StoreData>,
    obj_struct: &wasmtime::Rooted<wasmtime::StructRef>,
    slot: u32,
    value: &Val,
) -> wasmtime::Result<()> {
    let values = field_array(caller, obj_struct, 2)?;
    let names = field_array(caller, obj_struct, 1)?;
    let slot_name = names.get(&mut *caller, slot)?;
    values.set(&mut *caller, slot, *value)?;
    super::mark_field_present(caller, &slot_name)
}

/// A write through a structural view of a built-in value: the properties the
/// prelude declares writable go to their host setters, and any other write
/// throws a `TypeError`. JavaScript throws the same for a read-only property
/// (`size`) but would add a new one; a built-in here has no room for it.
async fn set_builtin_property(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    key: &[u16],
    value: &Val,
) -> wasmtime::Result<()> {
    let name = String::from_utf16_lossy(key);
    let intr = crate::runtime::intrinsic_types::intrinsic_types(&mut *caller)?;
    let (array, uint8_array) = (intr.array.clone(), intr.uint8_array.clone());
    let is_a = |caller: &mut Caller<'_, StoreData>, ty: &wasmtime::StructType| match object {
        Val::AnyRef(Some(any)) => match any.as_struct(&mut *caller)? {
            Some(st) => st.matches_ty(&*caller, ty),
            None => Ok(false),
        },
        _ => Ok(false),
    };
    // `xs[i] = v` through a generic `o[k]`: in range only, as a static write.
    // A number that is no index (`-1`, `1.5`, `NaN`) is out of range there too.
    let number = name
        .parse::<f64>()
        .ok()
        .filter(|number| crate::runtime::number::format_number_js(*number) == name);
    let result = if let Some(index) = number
        && is_a(caller, &array)?
    {
        set_array_element(caller, object, index, value)
    } else if (number.is_some() || name == "-0") && is_a(caller, &uint8_array)? {
        set_uint8_element(caller, object, number, value).await
    } else if name == "length" && is_a(caller, &array)? {
        let length = crate::runtime::host::read_boxed_number(caller, value, "Array#length")?;
        super::super::array::set_length(caller, object, length)
    } else {
        Err(crate::runtime::host::type_error(format!(
            "Cannot set property '{name}' of a built-in value"
        )))
    };
    result.map_err(|error| crate::runtime::host::throw_host_error(caller, error))
}

fn set_array_element(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    index: f64,
    value: &Val,
) -> wasmtime::Result<()> {
    let storage = crate::runtime::array_storage::ArrayStorage::read(caller, object)?;
    storage.ensure_writable(caller)?;
    let index = existing_element(index, storage.len, super::super::index::IndexAccess::Write)?;
    fuel::charge(&mut *caller, fuel::ELEM, 1)?;
    storage
        .backing
        .set(&mut *caller, index, *value)
        .map_err(crate::runtime::host::fatal_host_error)
}

/// A byte written through a generic `o[k]` coerces the value with JS `ToNumber`
/// and wraps as a static write does; `"-0"` (`index == None`), indices outside
/// `0..length`, and non-integers are ignored without throwing.
async fn set_uint8_element(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    index: Option<f64>,
    value: &Val,
) -> wasmtime::Result<()> {
    let number = super::super::value::to_number(caller, value).await?;
    let Some(index) = index else {
        return Ok(());
    };
    let object = super::super::iterator::as_struct(caller, object, "Uint8Array")?;
    let Val::AnyRef(Some(backing)) = object.field(&mut *caller, 1)? else {
        return Err(crate::runtime::host::fatal_host_error(
            "invalid Uint8Array backing",
        ));
    };
    let backing = backing.unwrap_array(&mut *caller)?;
    let len = backing.len(&mut *caller)?;
    if !index.is_finite() || index.fract() != 0.0 || index < 0.0 || index >= f64::from(len) {
        return Ok(());
    }
    fuel::charge(&mut *caller, fuel::ELEM, 1)?;
    backing
        .set(
            &mut *caller,
            index as u32,
            Val::I32(i32::from(crate::runtime::number::to_uint8(number))),
        )
        .map_err(crate::runtime::host::fatal_host_error)
}

/// `index` as the position of an element below `len`, or the `RangeError` a
/// static write past it throws.
fn existing_element(
    index: f64,
    len: u32,
    access: super::super::index::IndexAccess,
) -> wasmtime::Result<u32> {
    if index.fract() != 0.0 || index < 0.0 || index >= f64::from(len) {
        return Err(crate::runtime::host::range_error(access.message(
            index,
            len as usize,
            "",
        )));
    }
    Ok(index as u32)
}

pub(super) fn has(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    name: &Val,
) -> wasmtime::Result<bool> {
    let key = read_string_units(caller, name, FIELD_NAME)?;
    if "length".encode_utf16().eq(key.iter().copied())
        && super::super::value::is_callable(caller, object)?
    {
        // Function.prototype.length remains after removal of the own property.
        return Ok(true);
    }
    let array = crate::runtime::intrinsic_types::intrinsic_types(&mut *caller)?
        .array
        .clone();
    if super::super::collection::is_a(caller, object, &array)? {
        let len = crate::runtime::array_storage::ArrayStorage::read(caller, object)?.len;
        fuel::charge(&mut *caller, fuel::SCAN, key.len() as u64)?;
        if super::integer_key(&key).is_some_and(|index| index < len)
            || "length".encode_utf16().eq(key.iter().copied())
        {
            return Ok(true);
        }
        if super::super::array::has_template_raw(caller, object, &key)? {
            return Ok(true);
        }
        let regex_match = crate::runtime::intrinsic_types::intrinsic_types(&mut *caller)?
            .regex_match_box
            .clone();
        if super::super::collection::is_a(caller, object, &regex_match)? {
            for name in ["index", "input", "groups"] {
                if name.encode_utf16().eq(key.iter().copied()) {
                    let object = super::super::iterator::as_struct(caller, object, "match array")?;
                    return super::super::regex::match_metadata_present(caller, &object, name);
                }
            }
        }
        return super::super::member::has_builtin_member(
            caller,
            crate::mangle::prelude("Array").as_str(),
            &key,
        );
    }
    if let Some(present) = has_without_shape(caller, object, &key)? {
        return Ok(present);
    }
    if let Some(property) = find(caller, object, &key, false, Visibility::IncludePrivate)?
        && field_is_present(caller, &property.name, &property.value)?
    {
        return Ok(true);
    }
    Ok(find(
        caller,
        object,
        &accessor_key("get ", &key)?,
        true,
        Visibility::IncludePrivate,
    )?
    .is_some()
        || find(
            caller,
            object,
            &accessor_key("set ", &key)?,
            true,
            Visibility::IncludePrivate,
        )?
        .is_some())
}

/// `key in object` for the objects that have no object shape: a `Uint8Array`,
/// a built-in constructor and a function. `None` for any other value, and for
/// a class read as a value, whose static members its value doesn't record.
fn has_without_shape(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    key: &[u16],
) -> wasmtime::Result<Option<bool>> {
    if shape_arrays(caller, object)?.is_some() {
        return Ok(None);
    }
    if let Some(len) = super::byte_len(caller, object)? {
        if let Some(index) = super::integer_key(key) {
            return Ok(Some(index < len));
        }
        let interface = crate::mangle::prelude("Uint8Array");
        return super::super::member::has_builtin_member(caller, interface.as_str(), key).map(Some);
    }
    if !super::super::value::is_callable(caller, object)?
        || super::static_value::class_value_constructor(caller, object)?.is_some()
    {
        return Ok(None);
    }
    let function = super::super::iterator::as_struct(caller, object, "function")?;
    match super::static_interface(caller, &function)? {
        Some(interface) => {
            super::super::member::has_builtin_member(caller, &interface, key).map(Some)
        }
        // A function has no other property a program can read.
        None => Ok(Some(false)),
    }
}

/// How a slot appears among a record's values; `None` when it has no entry
/// (a private field, a class method, an absent optional field, or a setter
/// alone).
#[derive(Clone, Copy)]
enum RecordEntry {
    Getter,
    Data,
}

/// The `"get "` prefix of a getter's slot name.
const GETTER_PREFIX: [u16; 4] = [b'g' as u16, b'e' as u16, b't' as u16, b' ' as u16];

/// The property of an accessor slot named `slot`: `x` for `get x` and `set x`,
/// whose prefixes are of one length.
pub(super) fn accessor_property(slot: &[u16]) -> Option<&[u16]> {
    slot.get(GETTER_PREFIX.len()..)
}

fn record_entry(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
    value: &Val,
) -> wasmtime::Result<Option<RecordEntry>> {
    if field_is_private(caller, name)?
        || is_method_slot(caller, name)?
        || is_protocol_slot(caller, name)?
    {
        return Ok(None);
    }
    if is_accessor_slot(caller, name)? {
        let getter = read_string_units(caller, name, FIELD_NAME)?.starts_with(&GETTER_PREFIX);
        return Ok(getter.then_some(RecordEntry::Getter));
    }
    Ok(field_is_present(caller, name, value)?.then_some(RecordEntry::Data))
}

fn key_matcher(caller: &mut Caller<'_, StoreData>, domain: &Val) -> wasmtime::Result<Type> {
    let json = crate::runtime::host::read_string_arg(caller, domain, "key domain")?;
    fuel::charge(&mut *caller, fuel::PARSE, json.len() as u64)?;
    let key: Type = serde_json::from_str(&json).map_err(|error| {
        crate::runtime::host::fatal_host_error(format!("invalid key domain: {error}"))
    })?;
    crate::type_size::check(&key)
        .map_err(|error| crate::runtime::host::fatal_host_error(error.to_string()))?;
    Ok(key)
}

fn match_key(
    caller: &mut Caller<'_, StoreData>,
    domain: &Type,
    units: &[u16],
) -> wasmtime::Result<bool> {
    crate::property_keys::matches_units(domain, units, false, &mut |work| {
        fuel::charge(&mut *caller, fuel::SCAN, work)
    })
    .map_err(|error| match error {
        crate::property_keys::MatchError::Work(error) => error,
        crate::property_keys::MatchError::Allocation => {
            crate::runtime::host::fatal_host_error("could not allocate key matcher state")
        }
    })
}

fn matches_entry(
    caller: &mut Caller<'_, StoreData>,
    matcher: &Type,
    name: &Val,
    entry: &Option<RecordEntry>,
    had_effect: bool,
) -> wasmtime::Result<bool> {
    if had_effect {
        return fuel::settle_result(caller, |caller| {
            matches_entry(caller, matcher, name, entry, false)
        });
    }
    let Some(entry) = entry else {
        return Ok(false);
    };
    let units = read_string_units(caller, name, FIELD_NAME)?;
    let units = match entry {
        RecordEntry::Getter => accessor_property(&units)
            .ok_or_else(|| crate::runtime::host::fatal_host_error("getter name prefix missing"))?,
        RecordEntry::Data => &units,
    };
    match_key(caller, matcher, units)
}

fn getter_is_shadowed_by_own_data(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    getter_name: &Val,
    had_effect: bool,
) -> wasmtime::Result<bool> {
    if had_effect {
        return fuel::settle_result(caller, |caller| {
            getter_is_shadowed_by_own_data(caller, object, getter_name, false)
        });
    }
    let units = read_string_units(caller, getter_name, FIELD_NAME)?;
    let Some(prop) = accessor_property(&units) else {
        return Ok(false);
    };
    let obj_struct = super::super::iterator::as_struct(caller, object, "record receiver")?;
    Ok(matches!(
        super::index::lookup_own_data(caller, &obj_struct, prop, true)?,
        Some((_, true))
    ))
}

async fn values(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    domain: &Val,
) -> wasmtime::Result<Val> {
    let Some((names, fields)) = shape_arrays(caller, object)? else {
        return Ok(Val::AnyRef(None));
    };
    let matcher = key_matcher(caller, domain)?;
    let count = super::field_count(caller, object)?;
    let mut had_effect = false;
    // A getter's result is held by nothing while the next getter runs.
    let mut result = KeptValues::with_capacity(caller, count as usize)?;
    for slot in 0..count {
        let name = names.get(&mut *caller, slot)?;
        let value = fields.get(&mut *caller, slot)?;
        let entry = if had_effect {
            fuel::settle_result(caller, |caller| record_entry(caller, &name, &value))?
        } else {
            record_entry(caller, &name, &value)?
        };
        if !matches_entry(caller, &matcher, &name, &entry, had_effect)? {
            continue;
        }
        match entry {
            Some(RecordEntry::Getter) => {
                if getter_is_shadowed_by_own_data(caller, object, &name, had_effect)? {
                    continue;
                }
                had_effect = true;
                let got = super::super::closure::read(caller, &value, "record getter")?
                    .call_with_receiver(caller, *object, &[])
                    .await?;
                result.push(caller, got)?;
            }
            Some(RecordEntry::Data) => {
                let checked =
                    checked_data_value(caller, object, slot, value, &mut had_effect).await?;
                result.push(caller, checked)?;
            }
            None => {}
        }
    }
    let array = if had_effect {
        fuel::settle_result(caller, |caller| {
            write_submilli_array_struct(caller, result.values())
        })?
    } else {
        write_submilli_array_struct(caller, result.values())?
    };
    Ok(Val::AnyRef(Some(array.to_anyref())))
}

/// The JSON-quoted keys of the first `count` values `#recordValues` returned,
/// which name a failed record cast's entries. A record check asks once, when
/// it first renders a path: on a failure, including a rejected union
/// alternative, or before a recursive validator call. A passing cast of a
/// record without either never walks its keys.
///
/// The keys are read after `#recordValues` ran the record's getters, so a getter
/// that makes an absent optional field present shifts the keys after it. The
/// result always holds `count` keys, so the cast never reads past its end: if
/// the walk finds fewer entries, the rest are named by their positions.
fn quoted_keys(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    count: f64,
    domain: &Val,
) -> wasmtime::Result<Val> {
    let matcher = key_matcher(caller, domain)?;
    let Some((names, fields)) = shape_arrays(caller, object)? else {
        return Err(crate::runtime::host::fatal_host_error(
            "record keys of a value that is not an object",
        ));
    };
    let slots = super::field_count(caller, object)?;
    fuel::charge(&mut *caller, fuel::ELEM, u64::from(slots))?;
    // `count` is the length of the values array, and the cast reads a key for
    // each of its positions, so the result always holds exactly `count` keys.
    let wanted = count as usize;
    let mut keys = KeptValues::with_capacity(caller, wanted)?;
    for slot in 0..slots {
        if keys.values().len() >= wanted {
            break;
        }
        let name = names.get(&mut *caller, slot)?;
        let value = fields.get(&mut *caller, slot)?;
        let Some(entry) = record_entry(caller, &name, &value)? else {
            continue;
        };
        if !matches_entry(caller, &matcher, &name, &Some(entry), false)? {
            continue;
        }
        if matches!(entry, RecordEntry::Getter)
            && getter_is_shadowed_by_own_data(caller, object, &name, false)?
        {
            continue;
        }
        let units = read_string_units(caller, &name, FIELD_NAME)?;
        let key = match entry {
            RecordEntry::Getter => accessor_property(&units).unwrap_or_default(),
            RecordEntry::Data => &units,
        };
        let quoted = crate::runtime::prelude::vtable::quote_string(caller, key)?;
        keys.push(caller, quoted)?;
    }
    while keys.values().len() < wanted {
        let position: Vec<u16> = keys.values().len().to_string().encode_utf16().collect();
        let quoted = crate::runtime::prelude::vtable::quote_string(caller, &position)?;
        keys.push(caller, quoted)?;
    }
    Ok(Val::AnyRef(Some(
        write_submilli_array_struct(caller, keys.values())?.to_anyref(),
    )))
}

pub(super) fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = crate::runtime::intrinsic_types::build_intrinsic_types(&engine)?;
    let object = ValType::Ref(RefType::new(true, HeapType::ConcreteStruct(intr.object)));
    let string = ValType::Ref(RefType::new(false, HeapType::ConcreteStruct(intr.string)));
    for name in [GET_FIELD, GET_REQUIRED_FIELD, "#setField", "#recordValues"] {
        let mut params = vec![object.clone()];
        params.push(string.clone());
        if name == "#setField" {
            params.push(object.clone());
        }
        let results = if name == "#setField" {
            vec![]
        } else {
            vec![object.clone()]
        };
        register_host_fn_async(
            linker,
            MODULE_NAME,
            ctor_key(name),
            FuncType::new(&engine, params, results),
            move |caller, params, results| {
                Box::pin(async move {
                    match (name, params, results) {
                        (GET_FIELD, [object, key], [result]) => {
                            *result = get(caller, object, key).await?;
                        }
                        (GET_REQUIRED_FIELD, [object, key], [result]) => {
                            *result = get_required(caller, object, key).await?;
                        }
                        ("#setField", [object, key, value], []) => {
                            set(caller, object, key, value).await?;
                        }
                        ("#recordValues", [object, domain], [result]) => {
                            *result = values(caller, object, domain).await?;
                        }
                        _ => {
                            return Err(crate::runtime::host::fatal_host_error(
                                "invalid dynamic object host ABI",
                            ));
                        }
                    }
                    Ok(())
                })
            },
        )?;
    }
    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("#quotedRecordKeys"),
        FuncType::new(
            &engine,
            [object.clone(), ValType::F64, string.clone()],
            [object.clone()],
        ),
        |caller, params, results| {
            let ([object, Val::F64(count), domain], [result]) = (params, results) else {
                return Err(crate::runtime::host::fatal_host_error(
                    "invalid record keys host ABI",
                ));
            };
            *result = quoted_keys(caller, object, f64::from_bits(*count), domain)?;
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("#matchesKeyDomain"),
        FuncType::new(&engine, [object.clone(), string.clone()], [ValType::I32]),
        |caller, params, results| {
            let ([value, domain], [result]) = (params, results) else {
                return Err(crate::runtime::host::fatal_host_error(
                    "invalid key matching host ABI",
                ));
            };
            let matcher = key_matcher(caller, domain)?;
            let units = read_string_units(caller, value, "template value")?;
            *result = Val::I32(i32::from(match_key(caller, &matcher, &units)?));
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("#hasField"),
        FuncType::new(&engine, [object, string], [ValType::I32]),
        |caller, params, results| {
            let ([object, key], [result]) = (params, results) else {
                return Err(crate::runtime::host::fatal_host_error(
                    "invalid property presence host ABI",
                ));
            };
            *result = Val::I32(i32::from(has(caller, object, key)?));
            Ok(())
        },
    )
}

pub(super) fn declare(defs: &mut PackageDeclaration) {
    for name in [
        GET_FIELD,
        GET_REQUIRED_FIELD,
        "#setField",
        "#recordValues",
        "#hasField",
        "#matchesKeyDomain",
    ] {
        let mut params = vec![Param::new("object", Type::Unknown)];
        params.push(Param::new("key", Type::String));
        if name == "#setField" {
            params.push(Param::new("value", Type::Unknown));
        }
        let ret = match name {
            "#setField" => Type::Void,
            "#hasField" | "#matchesKeyDomain" => Type::Boolean,
            _ => Type::Unknown,
        };
        declare_method(defs, name, ctor_key(name), params, ret);
    }
    declare_method(
        defs,
        "#quotedRecordKeys",
        ctor_key("#quotedRecordKeys"),
        vec![
            Param::new("object", Type::Unknown),
            Param::new("count", Type::Number),
            Param::new("domain", Type::String),
        ],
        Type::Unknown,
    );
}
