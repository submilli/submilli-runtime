//! The Rust port of the prelude's `ObjectConstructor` statics —
//! `Object.keys`/`values`/`entries`/`hasOwn`/`is` — reading the `$ObjectShape`
//! field-name/field-value arrays directly. Every per-arity object subtype
//! subtypes `$ObjectShape`, so one `matches_ty` test covers them all. A string
//! or an array, which `{}` holds, lists its indices; any other value takes the
//! "no fields" path (`[]`/`false`), and a null receiver throws a catchable
//! `Error`, matching the Wasm bodies in `codegen/prelude/object_shape.rs`.

use crate::runtime::host::{abi_arg, abi_result};
mod assign;
mod delete;
mod dynamic;
mod from_entries;
mod group_by;
pub(crate) use group_by::map_group_by;
mod index;
mod protocol;
pub(super) mod static_value;
pub(super) use static_value::static_interface;

use wasmtime::{
    ArrayRef, ArrayRefPre, Caller, FuncType, HeapType, Linker, RefType, Rooted, StructRef,
    StructRefPre, StructType, Val, ValType,
};

use crate::MangledName;
use crate::runtime::StoreData;
use crate::runtime::array_storage::ArrayStorage;
use crate::runtime::host::{
    host_object_vtable, intrinsic_array_type, intrinsic_string_type, register_host_fn,
    register_host_fn_async, type_error, write_submilli_array_struct, write_submilli_string_struct,
    write_submilli_string_struct_units,
};
use crate::runtime::intrinsic_types::{build_intrinsic_types, intrinsic_types};
use crate::runtime::prelude::collection::{FIELD_NAME, is_a};
use crate::runtime::prelude::iterator::as_struct;
use crate::runtime::prelude::vtable::{dispatch_vtable_slot, read_string_units};
use crate::runtime::prelude::{MODULE_NAME, declare_method};
use crate::{PackageDeclaration, Param, Type};

fn ctor_key(method: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("ObjectConstructor"), method)
}

/// Canonical array-index property names, excluding 2^32 - 1.
pub(super) fn integer_key(units: &[u16]) -> Option<u32> {
    if units.is_empty() || (units.len() > 1 && units.first() == Some(&48)) {
        return None;
    }
    let mut number = 0_u32;
    for &unit in units {
        let digit = unit.checked_sub(48).filter(|digit| *digit <= 9)?;
        number = number.checked_mul(10)?.checked_add(u32::from(digit))?;
    }
    (number < u32::MAX).then_some(number)
}

#[derive(Clone, Copy)]
enum Enumerate {
    Keys,
    Values,
    Entries,
}

impl Enumerate {
    fn method(self) -> &'static str {
        match self {
            Enumerate::Keys => "keys",
            Enumerate::Values => "values",
            Enumerate::Entries => "entries",
        }
    }
}

pub(super) fn find_data_slot(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    key: &[u16],
) -> wasmtime::Result<Option<u32>> {
    let object = as_struct(caller, object, "object equality receiver")?;
    index::lookup(caller, &object, key, false, false)
}

/// Find a present own data property slot for `key`, ignoring prototype method,
/// protocol, accessor, and absent slots.
pub(super) fn find_own_data_slot(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    key: &[u16],
) -> wasmtime::Result<Option<u32>> {
    let object = as_struct(caller, object, "own property lookup receiver")?;
    Ok(match index::lookup_own_data(caller, &object, key, false)? {
        Some((slot, true)) => Some(slot),
        _ => None,
    })
}

pub(super) fn find_field_slot(
    caller: &mut Caller<'_, StoreData>,
    object: &Rooted<StructRef>,
    key: &[u16],
    accessor: bool,
) -> wasmtime::Result<Option<u32>> {
    index::lookup(caller, object, key, accessor, false)
}

pub(crate) fn data_field_count(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
) -> wasmtime::Result<usize> {
    let Some((names, values)) = shape_arrays(caller, object)? else {
        return Ok(0);
    };
    let count = field_count(caller, object)?;
    let mut present = 0;
    for slot in 0..count {
        let name = names.get(&mut *caller, slot)?;
        let value = values.get(&mut *caller, slot)?;
        if !field_is_present(caller, &name, &value)?
            || is_accessor_slot(caller, &name)?
            || is_method_slot(caller, &name)?
        {
            continue;
        }
        if is_protocol_slot(caller, &name)? {
            let units = read_string_units(caller, &name, FIELD_NAME)?;
            if find_own_data_slot(caller, object, &units)?.is_some() {
                continue;
            }
        }
        present += 1;
    }
    Ok(present)
}

pub(crate) fn field_count(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
) -> wasmtime::Result<u32> {
    let object = as_struct(caller, object, "object field count")?;
    index::len(caller, &object)
}

/// Scalar property value read from a plain guest object (`string | number | boolean | null`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PlainScalar {
    String(String),
    Number(f64),
    Bool(bool),
    Null,
}

/// Verify that `obj` is an exact plain `$ObjectShape` data object without
/// accessors, methods, protocol slots, or private fields.
///
/// Rejects class instances, `Error`, arrays, maps, host backings, and objects
/// carrying getters/setters, methods, or private fields with `TypeError`.
/// Bounds iteration by `index::len` and charges `fuel::ELEM` per inspected slot.
pub(crate) fn ensure_plain_data_object(
    caller: &mut Caller<'_, StoreData>,
    obj: &Val,
    context: &str,
) -> wasmtime::Result<()> {
    use crate::runtime::fuel;

    let st = plain_object_struct(caller, obj, context)?;
    let names = field_array(caller, &st, 1)?;
    let count = index::len(caller, &st)?;
    for slot in 0..count {
        fuel::charge(&mut *caller, fuel::ELEM, 1)?;
        let name = names.get(&mut *caller, slot)?;
        ensure_plain_data_slot(caller, &name, context)?;
    }
    Ok(())
}

/// Read present own data properties from an exact plain `$ObjectShape` object,
/// requiring every value to be a JSON scalar (`string | finite number | boolean | null`).
///
/// Rejects class instances, `Error`, arrays, maps, host backings, accessors, methods,
/// protocol slots, private fields, lone UTF-16 surrogates, `undefined`, `NaN`/`Infinity`,
/// and non-scalar values with `TypeError`. Bounds iteration strictly by `index::len`
/// (never `names.len()`, avoiding spare slots on dynamically grown objects), charges
/// `fuel::ELEM` per inspected slot, and checks raw UTF-16 code-unit lengths before
/// copying strings out of Wasm GC.
pub(crate) fn bounded_plain_scalar_entries(
    caller: &mut Caller<'_, StoreData>,
    obj: &Val,
    max_entries: usize,
    max_total_bytes: usize,
    context: &str,
) -> wasmtime::Result<Vec<(String, PlainScalar)>> {
    use crate::runtime::fuel;
    use crate::runtime::host::{range_error, read_boxed_number};
    use crate::runtime::prelude::collection::unbox_bool;

    let st = plain_object_struct(caller, obj, context)?;
    let intr = intrinsic_types(&mut *caller)?;
    let names = field_array(caller, &st, 1)?;
    let values = field_array(caller, &st, 2)?;
    let count = index::len(caller, &st)?;

    let mut out = Vec::new();
    let mut total_bytes: usize = 0;

    for slot in 0..count {
        fuel::charge(&mut *caller, fuel::ELEM, 1)?;
        let name = names.get(&mut *caller, slot)?;
        let value = values.get(&mut *caller, slot)?;
        ensure_plain_data_slot(caller, &name, context)?;
        if !field_is_present(caller, &name, &value)? {
            continue;
        }
        if out.len() >= max_entries {
            return Err(range_error(format!(
                "{context}: at most {max_entries} entries allowed"
            )));
        }
        let key = read_bounded_strict_utf8_string(
            caller,
            &name,
            &mut total_bytes,
            max_total_bytes,
            "property names",
            context,
        )?;

        let scalar = if matches!(value, Val::AnyRef(None)) {
            PlainScalar::Null
        } else if super::undefined::is_undefined(caller, &value)? {
            return Err(type_error(format!(
                "{context}: property values must be string, finite number, boolean, or null (not undefined)"
            )));
        } else if is_a(caller, &value, &intr.string)? {
            let text = read_bounded_strict_utf8_string(
                caller,
                &value,
                &mut total_bytes,
                max_total_bytes,
                "string values",
                context,
            )?;
            PlainScalar::String(text)
        } else if is_a(caller, &value, &intr.boxed_number)? {
            let n = read_boxed_number(caller, &value, context)?;
            if !n.is_finite() {
                return Err(type_error(format!(
                    "{context}: numeric values must be finite"
                )));
            }
            // Normalize -0.0 to 0.0 for deterministic fingerprinting and equality.
            let n = if n == 0.0 { 0.0 } else { n };
            PlainScalar::Number(n)
        } else if is_a(caller, &value, &intr.boxed_boolean)? {
            PlainScalar::Bool(unbox_bool(caller, &value)?)
        } else {
            return Err(type_error(format!(
                "{context}: property values must be string, finite number, boolean, or null"
            )));
        };
        out.push((key, scalar));
    }
    Ok(out)
}

fn plain_object_struct(
    caller: &mut Caller<'_, StoreData>,
    obj: &Val,
    context: &str,
) -> wasmtime::Result<Rooted<StructRef>> {
    let intr = intrinsic_types(&mut *caller)?;
    let Val::AnyRef(Some(any)) = obj else {
        return Err(type_error(format!("{context}: expected a plain object")));
    };
    let Some(st) = any.as_struct(&mut *caller)? else {
        return Err(type_error(format!("{context}: expected a plain object")));
    };
    if !StructType::eq(&st.ty(&*caller)?, &intr.object_shape) {
        return Err(type_error(format!("{context}: expected a plain object")));
    }
    Ok(st)
}

fn ensure_plain_data_slot(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
    context: &str,
) -> wasmtime::Result<()> {
    if is_accessor_slot(caller, name)?
        || is_method_slot(caller, name)?
        || is_protocol_slot(caller, name)?
        || field_is_private(caller, name)?
    {
        return Err(type_error(format!(
            "{context}: expected a plain data object without accessors, methods, or private fields"
        )));
    }
    Ok(())
}

fn read_bounded_strict_utf8_string(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    total_bytes: &mut usize,
    max_total_bytes: usize,
    label: &str,
    context: &str,
) -> wasmtime::Result<String> {
    use crate::runtime::fuel;
    use crate::runtime::host::{range_error, read_string_arg_units, string_code_unit_len};

    let remaining = max_total_bytes.saturating_sub(*total_bytes);
    let units_len = string_code_unit_len(caller, val, context)?;
    if units_len > remaining {
        return Err(range_error(format!(
            "{context}: exceeds maximum size of {max_total_bytes} bytes"
        )));
    }
    let raw = read_string_arg_units(caller, val, context)?;
    fuel::charge(&mut *caller, fuel::SCAN, raw.len() as u64)?;
    let text = String::from_utf16(&raw).map_err(|_| {
        type_error(format!(
            "{context}: {label} must not contain lone UTF-16 surrogates"
        ))
    })?;
    *total_bytes = total_bytes.saturating_add(text.len());
    if *total_bytes > max_total_bytes {
        return Err(range_error(format!(
            "{context}: exceeds maximum size of {max_total_bytes} bytes"
        )));
    }
    Ok(text)
}

/// The `$ObjectShape` field arrays `(field_names, object_fields)` of `obj`, or
/// `None` when `obj` is any other (non-null) value — the "no fields" path.
fn shape_arrays(
    caller: &mut Caller<'_, StoreData>,
    obj: &Val,
) -> wasmtime::Result<Option<(Rooted<ArrayRef>, Rooted<ArrayRef>)>> {
    let Val::AnyRef(Some(any)) = obj else {
        return Ok(None);
    };
    let Some(st) = any.as_struct(&mut *caller)? else {
        return Ok(None);
    };
    let shape = intrinsic_types(&mut *caller)?.object_shape.clone();
    if !st.matches_ty(&*caller, &shape)? {
        return Ok(None);
    }
    let names = field_array(caller, &st, 1)?;
    let values = field_array(caller, &st, 2)?;
    Ok(Some((names, values)))
}

pub(super) fn field_array(
    caller: &mut Caller<'_, StoreData>,
    st: &Rooted<StructRef>,
    idx: usize,
) -> wasmtime::Result<Rooted<ArrayRef>> {
    match st.field(&mut *caller, idx)? {
        Val::AnyRef(Some(a)) => a.unwrap_array(&mut *caller),
        other => Err(wasmtime::Error::msg(format!(
            "$ObjectShape field {idx} is not an array: {other:?}"
        ))),
    }
}

/// An optional nullish slot has a separate presence flag on its field name.
pub(crate) fn field_is_present(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
    value: &Val,
) -> wasmtime::Result<bool> {
    if !super::undefined::is_nullish(caller, value)? {
        return Ok(true);
    }
    let name = as_struct(caller, name, "field name")?;
    let string = intrinsic_types(&mut *caller)?.string.clone();
    if StructType::eq(&name.ty(&*caller)?, &string) {
        return Ok(true);
    }
    Ok(matches!(
        name.field(&mut *caller, 3)?,
        Val::I32(value) if value != 0 && value != crate::codegen::field_names::SPARE_SLOT_MARKER
    ))
}

fn enumerate(
    caller: &mut Caller<'_, StoreData>,
    obj: &Val,
    kind: Enumerate,
) -> wasmtime::Result<Val> {
    if super::undefined::is_nullish(caller, obj)? {
        // ToObject throws a `TypeError` for `null` and `undefined`.
        return Err(type_error(format!(
            "Object.{} called on null or undefined",
            kind.method()
        )));
    }
    if let Some(indexed) = indexed_entries(caller, obj)? {
        return enumerated(caller, indexed, kind);
    }
    let mut elems = Vec::new();
    if let Some((names, values)) = shape_arrays(caller, obj)? {
        let len = field_count(caller, obj)?;
        crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::ELEM, u64::from(len))?;
        let error_slots = super::error::non_enumerable_slots(caller, obj)?;
        let ordered_bytes = (len as usize)
            .checked_mul(std::mem::size_of::<(Option<u32>, usize, u32)>())
            .ok_or_else(|| crate::runtime::host::fatal_host_error("enumeration buffer overflow"))?;
        let _ordered_memory = crate::runtime::limits::HostBytes::new(
            &caller.data().tenant_limits,
            ordered_bytes as u64,
        )?;
        let mut ordered: Vec<(Option<u32>, usize, u32)> = Vec::new();
        ordered
            .try_reserve_exact(len as usize)
            .map_err(crate::runtime::host::fatal_host_error)?;
        let mut has_integer = false;
        for i in 0..len {
            if error_slots.as_ref().is_some_and(|hidden| hidden.hides(i)) {
                continue;
            }
            let name = names.get(&mut *caller, i)?;
            let value = values.get(&mut *caller, i)?;
            if !field_is_present(caller, &name, &value)?
                || field_is_internal(caller, &name)?
                || is_accessor_slot(caller, &name)?
                || is_method_slot(caller, &name)?
                || is_protocol_slot(caller, &name)?
            {
                continue;
            }
            let units = read_string_units(caller, &name, FIELD_NAME)?;
            let integer = integer_key(&units);
            if integer.is_some() {
                has_integer = true;
            }
            ordered.push((integer, ordered.len(), i));
        }
        if has_integer {
            crate::runtime::fuel::charge_host_fuel(
                &mut *caller,
                crate::runtime::fuel::sort_cost(ordered.len() as u64),
            )?;
            ordered.sort_unstable_by_key(|&(integer, position, _)| {
                (
                    integer.is_none(),
                    integer.map_or(position as u64, u64::from),
                    position,
                )
            });
        }
        let elem_bytes = ordered
            .len()
            .checked_mul(std::mem::size_of::<Val>())
            .ok_or_else(|| crate::runtime::host::fatal_host_error("enumeration buffer overflow"))?;
        let _elem_memory = crate::runtime::limits::HostBytes::new(
            &caller.data().tenant_limits,
            elem_bytes as u64,
        )?;
        elems
            .try_reserve_exact(ordered.len())
            .map_err(crate::runtime::host::fatal_host_error)?;
        for (_, _, i) in ordered {
            let elem = match kind {
                Enumerate::Keys => names.get(&mut *caller, i)?,
                Enumerate::Values => values.get(&mut *caller, i)?,
                Enumerate::Entries => {
                    let name = names.get(&mut *caller, i)?;
                    let value = values.get(&mut *caller, i)?;
                    let pair = write_submilli_array_struct(caller, &[name, value])?;
                    Val::AnyRef(Some(pair.to_anyref()))
                }
            };
            elems.push(elem);
        }
    }
    let arr = write_submilli_array_struct(caller, &elems)?;
    Ok(Val::AnyRef(Some(arr.to_anyref())))
}

/// The `$Array` of `entries` that `Object.keys`, `values` or `entries` gives.
fn enumerated(
    caller: &mut Caller<'_, StoreData>,
    indexed: IndexedEntries,
    kind: Enumerate,
) -> wasmtime::Result<Val> {
    let mut elems = Vec::new();
    elems
        .try_reserve_exact(indexed.entries.len())
        .map_err(crate::runtime::host::fatal_host_error)?;
    for (name, value) in indexed.entries {
        elems.push(match kind {
            Enumerate::Keys => name,
            Enumerate::Values => value,
            Enumerate::Entries => {
                let pair = write_submilli_array_struct(caller, &[name, value])?;
                Val::AnyRef(Some(pair.to_anyref()))
            }
        });
    }
    let arr = write_submilli_array_struct(caller, &elems)?;
    Ok(Val::AnyRef(Some(arr.to_anyref())))
}

/// The named values [`indexed_entries`] lists, with the tenant's charge for
/// the host memory that holds them.
struct IndexedEntries {
    entries: Vec<(Val, Val)>,
    _memory: crate::runtime::limits::HostBytes,
}

/// The index properties `"0"`, `"1"`, … of a string, an array or a
/// `Uint8Array`, with their one-unit strings, elements or bytes, or `None` for
/// any other value. None is an object shape, but `{}` holds each, as in
/// TypeScript, and `Object.keys` and spread list their indices as JavaScript
/// does.
fn indexed_entries(
    caller: &mut Caller<'_, StoreData>,
    obj: &Val,
) -> wasmtime::Result<Option<IndexedEntries>> {
    if let Some(len) = byte_len(caller, obj)? {
        return byte_entries(caller, obj, len).map(Some);
    }
    let intr = intrinsic_types(&mut *caller)?;
    let values = if is_a(caller, obj, &intr.string)? {
        let units = read_string_units(caller, obj, "indexed string")?;
        let mut values = Vec::with_capacity(units.len());
        for unit in units {
            let one = write_submilli_string_struct_units(caller, &[unit])?;
            values.push(Val::AnyRef(Some(one.to_anyref())));
        }
        values
    } else if is_a(caller, obj, &intr.array)? {
        ArrayStorage::read(caller, obj)?.snapshot(caller)?
    } else {
        return Ok(None);
    };
    let mut entries = Vec::with_capacity(values.len());
    for (index, value) in values.into_iter().enumerate() {
        let name = write_submilli_string_struct(caller, &index.to_string())?;
        entries.push((Val::AnyRef(Some(name.to_anyref())), value));
    }
    if is_a(caller, obj, &intr.regex_match_box)? {
        let object = as_struct(caller, obj, "match array")?;
        for property in ["index", "input", "groups"] {
            if !super::regex::match_metadata_present(caller, &object, property)? {
                continue;
            }
            let name = write_submilli_string_struct(caller, property)?;
            let value = super::regex::match_metadata(caller, &[*obj], property)?;
            entries.push((Val::AnyRef(Some(name.to_anyref())), value));
        }
    }
    Ok(Some(IndexedEntries {
        entries,
        _memory: crate::runtime::limits::HostBytes::new(&caller.data().tenant_limits, 0)?,
    }))
}

/// The bytes of a `Uint8Array` by index, boxed. Listing one takes far more
/// memory than the byte does, so the tenant pays for it first.
fn byte_entries(
    caller: &mut Caller<'_, StoreData>,
    obj: &Val,
    len: u32,
) -> wasmtime::Result<IndexedEntries> {
    // An entry here, and its value in the list the caller builds.
    let entry_bytes = std::mem::size_of::<[Val; 3]>() as u64;
    let memory = crate::runtime::limits::HostBytes::new(
        &caller.data().tenant_limits,
        u64::from(len).saturating_mul(entry_bytes),
    )?;
    crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::ELEM, u64::from(len))?;
    let bytes = crate::runtime::host::read_uint8_array_arg(caller, obj, "Uint8Array")?;
    let mut entries = Vec::new();
    entries
        .try_reserve_exact(bytes.len())
        .map_err(crate::runtime::host::fatal_host_error)?;
    for (index, byte) in bytes.into_iter().enumerate() {
        let name = write_submilli_string_struct(caller, &index.to_string())?;
        let number = crate::runtime::host::write_boxed_number_struct(caller, f64::from(byte))?;
        entries.push((
            Val::AnyRef(Some(name.to_anyref())),
            Val::AnyRef(Some(number.to_anyref())),
        ));
    }
    Ok(IndexedEntries {
        entries,
        _memory: memory,
    })
}

/// The length of a `Uint8Array`, or `None` for any other value.
fn byte_len(caller: &mut Caller<'_, StoreData>, obj: &Val) -> wasmtime::Result<Option<u32>> {
    let bytes = intrinsic_types(&mut *caller)?.uint8_array.clone();
    if !is_a(caller, obj, &bytes)? {
        return Ok(None);
    }
    let len = crate::runtime::host::uint8_array_len(caller, obj, "Uint8Array")?;
    u32::try_from(len)
        .map(Some)
        .map_err(crate::runtime::host::fatal_host_error)
}

/// The length of a string (in UTF-16 units), an array or a `Uint8Array`, or
/// `None` for any other value.
fn indexed_len(caller: &mut Caller<'_, StoreData>, obj: &Val) -> wasmtime::Result<Option<u32>> {
    let intr = intrinsic_types(&mut *caller)?;
    if is_a(caller, obj, &intr.string)? {
        let len = crate::runtime::host::string_code_unit_len(caller, obj, "indexed string")?;
        return Ok(Some(u32::try_from(len).unwrap_or(u32::MAX)));
    }
    if is_a(caller, obj, &intr.array)? {
        return Ok(Some(ArrayStorage::read(caller, obj)?.len));
    }
    byte_len(caller, obj)
}

/// A marked name identifies an internal accessor slot independently of its
/// spelling or current value; user data named `get x` remains ordinary data.
pub(crate) fn is_accessor_slot(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
) -> wasmtime::Result<bool> {
    name_has_marker(caller, name, crate::codegen::field_names::ACCESSOR_MARKER)
}

/// A class method's slot: the instance carries it for dispatch, but
/// JavaScript keeps methods on the prototype, so `Object.keys`, `hasOwn` and a
/// record check don't count it as an own property.
pub(crate) fn is_method_slot(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
) -> wasmtime::Result<bool> {
    name_has_marker(caller, name, crate::codegen::field_names::METHOD_MARKER)
}

/// A built-in iterator's `next` or `close`: not an own enumerable property.
pub(crate) fn is_protocol_slot(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
) -> wasmtime::Result<bool> {
    name_has_marker(caller, name, crate::codegen::field_names::PROTOCOL_MARKER)
}

fn name_has_marker(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
    marker: i32,
) -> wasmtime::Result<bool> {
    let name = as_struct(caller, name, "field name")?;
    let string = intrinsic_types(&mut *caller)?.string.clone();
    if StructType::eq(&name.ty(&*caller)?, &string) {
        return Ok(false);
    }
    Ok(matches!(name.field(&mut *caller, 3)?, Val::I32(flag) if flag == marker))
}

/// A private member or an internal slot (`Privacy::Private`, `Internal`).
pub(crate) fn field_is_private(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
) -> wasmtime::Result<bool> {
    Ok(matches!(
        name_privacy(caller, name)?,
        crate::codegen::field_names::PRIVATE | crate::codegen::field_names::INTERNAL
    ))
}

/// A built-in class's internal slot (`[[MapData]]`), which no property lookup
/// by name finds.
pub(crate) fn field_is_internal(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
) -> wasmtime::Result<bool> {
    Ok(name_privacy(caller, name)? == crate::codegen::field_names::INTERNAL)
}

/// A property a spread's type promises and its copy lacks.
fn field_is_promised(caller: &mut Caller<'_, StoreData>, name: &Val) -> wasmtime::Result<bool> {
    Ok(name_privacy(caller, name)? == crate::codegen::field_names::PROMISED)
}

/// A field name's privacy flag (`codegen::field_names::Privacy`), or
/// `field_names::PROMISED`. Only marked names carry one; an unmarked name, as
/// most host-created names are, is a public data property.
fn name_privacy(caller: &mut Caller<'_, StoreData>, name: &Val) -> wasmtime::Result<i32> {
    let name = as_struct(caller, name, "field name")?;
    if name.ty(&*caller)?.fields().count() < 5 {
        return Ok(crate::codegen::field_names::PUBLIC);
    }
    Ok(match name.field(&mut *caller, 4)? {
        Val::I32(privacy) => privacy,
        _ => crate::codegen::field_names::PUBLIC,
    })
}

/// Copy present own fields while preserving UTF-16 names and boxed values.
/// Each call snapshots its source before the next literal member is evaluated.
///
/// JavaScript copies no accessor of a class, and neither does this. A literal's
/// type may still promise the accessor's property, so no operand's method fills
/// it, and the copy keeps it as a promised slot. The last merge of a literal
/// without computed keys has a `shape`, and keeps only the names in it.
fn spread(
    caller: &mut Caller<'_, StoreData>,
    target: &Val,
    source: &Val,
    shape: &Val,
    mask: &Val,
) -> wasmtime::Result<Val> {
    let intr = intrinsic_types(&mut *caller)?;
    let mut host_memory = crate::runtime::limits::HostBytes::new(&caller.data().tenant_limits, 0)?;
    let mut own_entries: Vec<OwnEntry> = Vec::new();
    let mut own_index: std::collections::HashMap<Vec<u16>, usize> =
        std::collections::HashMap::new();
    let mut method_entries: Vec<MethodEntry> = Vec::new();
    let mut method_index: std::collections::HashMap<Vec<u16>, usize> =
        std::collections::HashMap::new();
    // The properties the operands' types promise, that a copy doesn't get.
    let mut promised: std::collections::BTreeSet<Vec<u16>> = std::collections::BTreeSet::new();
    let mut has_integer = false;
    if let Some((mask_names, _)) = shape_arrays(caller, mask)? {
        let mask_len = mask_names.len(&mut *caller)?;
        crate::runtime::fuel::charge(
            &mut *caller,
            crate::runtime::fuel::ELEM,
            u64::from(mask_len),
        )?;
    }
    let omitted = spread_omitted_fields(caller, mask)?;
    for (source_index, object) in [target, source].into_iter().enumerate() {
        if let Some(indexed) = indexed_entries(caller, object)? {
            crate::runtime::fuel::charge(
                &mut *caller,
                crate::runtime::fuel::ELEM,
                indexed.entries.len() as u64,
            )?;
            for (name, value) in indexed.entries {
                let units = read_string_units(caller, &name, FIELD_NAME)?;
                if source_index == 1 && omitted.contains(&units) {
                    continue;
                }
                let integer = integer_key(&units);
                if integer.is_some() {
                    has_integer = true;
                }
                insert_own_entry(
                    &caller.data().tenant_limits,
                    &mut host_memory,
                    &mut own_entries,
                    &mut own_index,
                    units,
                    integer,
                    name,
                    value,
                )?;
            }
            // `length` isn't enumerable, so the copy lacks it too.
            let length: Vec<u16> = "length".encode_utf16().collect();
            if !(source_index == 1 && omitted.contains(&length)) {
                host_memory.grow(
                    &caller.data().tenant_limits,
                    spread_key_map_bytes(length.len())?,
                )?;
                promised.insert(length);
            }
            continue;
        }
        let Some((names, values)) = shape_arrays(caller, object)? else {
            continue;
        };
        let count = field_count(caller, object)?;
        crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::ELEM, u64::from(count))?;
        let error_slots = super::error::non_enumerable_slots(caller, object)?;
        for index in 0..count {
            if error_slots
                .as_ref()
                .is_some_and(|hidden| hidden.hides(index))
            {
                continue;
            }
            let name = names.get(&mut *caller, index)?;
            let value = values.get(&mut *caller, index)?;
            if field_is_internal(caller, &name)? {
                continue;
            }
            if is_accessor_slot(caller, &name)? || !field_is_present(caller, &name, &value)? {
                if let Some(units) = promised_property(caller, &name)?
                    && !(source_index == 1 && omitted.contains(&units))
                {
                    host_memory.grow(
                        &caller.data().tenant_limits,
                        spread_key_map_bytes(units.len())?,
                    )?;
                    promised.insert(units);
                }
                continue;
            }
            let units = read_string_units(caller, &name, FIELD_NAME)?;
            if source_index == 1 && omitted.contains(&units) {
                continue;
            }
            // JavaScript doesn't copy a method at all, so it never replaces an
            // earlier or later own property. Surviving methods keep their
            // marked name so the copy doesn't list them, while still answering
            // static method calls. Protocol slots keep their marker and follow
            // own-property position.
            let is_method = is_method_slot(caller, &name)?;
            if is_method {
                if !own_index.contains_key(&units) {
                    insert_method_entry(
                        &caller.data().tenant_limits,
                        &mut host_memory,
                        &mut method_entries,
                        &mut method_index,
                        units,
                        name,
                        value,
                    )?;
                }
                continue;
            }
            let is_protocol = is_protocol_slot(caller, &name)?;
            let name = if is_protocol {
                name
            } else {
                copy_field_name(caller, name, true)?
            };
            let integer = integer_key(&units);
            if integer.is_some() {
                has_integer = true;
            }
            insert_own_entry(
                &caller.data().tenant_limits,
                &mut host_memory,
                &mut own_entries,
                &mut own_index,
                units,
                integer,
                name,
                value,
            )?;
        }
    }
    if has_integer {
        crate::runtime::fuel::charge_host_fuel(
            &mut *caller,
            crate::runtime::fuel::sort_cost(own_entries.len() as u64),
        )?;
        own_entries.sort_unstable_by_key(|entry| {
            (
                entry.integer.is_none(),
                entry.integer.map_or(entry.position as u64, u64::from),
                entry.position,
            )
        });
    }
    let shape_arrays_opt = shape_arrays(caller, shape)?;
    let shape_count = if shape_arrays_opt.is_some() {
        let count = field_count(caller, shape)?;
        crate::runtime::fuel::charge(&mut *caller, crate::runtime::fuel::ELEM, u64::from(count))?;
        count as usize
    } else {
        0
    };
    let out_bound = own_entries
        .len()
        .checked_add(method_entries.len())
        .and_then(|n| n.checked_add(promised.len()))
        .and_then(|n| n.checked_add(shape_count))
        .ok_or_else(|| crate::runtime::host::fatal_host_error("spread output count overflow"))?;
    let out_bytes = out_bound
        .checked_mul(std::mem::size_of::<Val>() * 2)
        .ok_or_else(|| crate::runtime::host::fatal_host_error("spread output buffer overflow"))?;
    host_memory.grow(&caller.data().tenant_limits, out_bytes as u64)?;
    let mut names_vec = Vec::new();
    let mut values_vec = Vec::new();
    names_vec
        .try_reserve_exact(out_bound)
        .map_err(crate::runtime::host::fatal_host_error)?;
    values_vec
        .try_reserve_exact(out_bound)
        .map_err(crate::runtime::host::fatal_host_error)?;
    for entry in own_entries {
        names_vec.push(entry.name);
        values_vec.push(entry.value);
    }
    method_index.retain(|units, _| !promised.contains(units));
    for entry in method_entries {
        if !own_index.contains_key(&entry.units) && method_index.contains_key(&entry.units) {
            names_vec.push(entry.name);
            values_vec.push(entry.value);
        }
    }
    if let Some((names, _)) = shape_arrays_opt {
        for index in 0..shape_count as u32 {
            let name = names.get(&mut *caller, index)?;
            let units = read_string_units(caller, &name, FIELD_NAME)?;
            if !own_index.contains_key(&units) && !method_index.contains_key(&units) {
                let entry_bytes = spread_key_map_bytes(units.len())?;
                host_memory.grow(&caller.data().tenant_limits, entry_bytes)?;
                own_index
                    .try_reserve(1)
                    .map_err(crate::runtime::host::fatal_host_error)?;
                names_vec.push(copy_field_name(caller, name, false)?);
                values_vec.push(super::undefined::value(caller)?);
                own_index.insert(units, names_vec.len() - 1);
            }
        }
    } else {
        // No shape names these, so they stay for a later merge or read.
        for units in promised {
            if !own_index.contains_key(&units) {
                let name =
                    crate::runtime::host::write_submilli_string_struct_units(caller, &units)?;
                let name = Val::AnyRef(Some(name.to_anyref()));
                names_vec.push(promised_field_name(caller, &name)?);
                values_vec.push(super::undefined::value(caller)?);
            }
        }
    }
    crate::runtime::fuel::charge(
        &mut *caller,
        crate::runtime::fuel::ELEM,
        (names_vec.len() as u64).saturating_mul(2),
    )?;
    let names_pre = ArrayRefPre::new(&mut *caller, intr.field_names.clone());
    let values_pre = ArrayRefPre::new(&mut *caller, intr.object_fields.clone());
    let shape_pre = StructRefPre::new(&mut *caller, intr.object_shape.clone());
    let names = ArrayRef::new_fixed(&mut *caller, &names_pre, &names_vec)?;
    let values = ArrayRef::new_fixed(&mut *caller, &values_pre, &values_vec)?;
    let vtable = host_object_vtable(caller)?;
    let object = StructRef::new(
        &mut *caller,
        &shape_pre,
        &[
            vtable,
            Val::AnyRef(Some(names.to_anyref())),
            Val::AnyRef(Some(values.to_anyref())),
            Val::AnyRef(None),
        ],
    )?;
    Ok(Val::AnyRef(Some(object.to_anyref())))
}

/// The property that an operand's accessor slot or absent slot `name` stands
/// for, when the operand's type may promise it: not a private accessor's, nor
/// an optional field's.
fn promised_property(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
) -> wasmtime::Result<Option<Vec<u16>>> {
    let is_accessor = is_accessor_slot(caller, name)?;
    let is_promised = if is_accessor {
        !field_is_private(caller, name)?
    } else {
        field_is_promised(caller, name)?
    };
    if !is_promised {
        return Ok(None);
    }
    let units = read_string_units(caller, name, FIELD_NAME)?;
    Ok(if is_accessor {
        dynamic::accessor_property(&units).map(<[u16]>::to_vec)
    } else {
        Some(units)
    })
}

struct OwnEntry {
    position: usize,
    integer: Option<u32>,
    name: Val,
    value: Val,
}

struct MethodEntry {
    units: Vec<u16>,
    name: Val,
    value: Val,
}

fn spread_key_map_bytes(units_len: usize) -> wasmtime::Result<u64> {
    let key_bytes = units_len
        .checked_mul(std::mem::size_of::<u16>())
        .and_then(|n| n.checked_add(std::mem::size_of::<(Vec<u16>, usize)>()))
        .ok_or_else(|| crate::runtime::host::fatal_host_error("spread key buffer overflow"))?;
    Ok(key_bytes as u64)
}

#[allow(clippy::too_many_arguments)]
fn insert_own_entry(
    limits: &crate::runtime::limits::TenantLimits,
    host_memory: &mut crate::runtime::limits::HostBytes,
    entries: &mut Vec<OwnEntry>,
    index: &mut std::collections::HashMap<Vec<u16>, usize>,
    units: Vec<u16>,
    integer: Option<u32>,
    name: Val,
    value: Val,
) -> wasmtime::Result<()> {
    if let Some(&pos) = index.get(&units)
        && let Some(entry) = entries.get_mut(pos)
    {
        entry.name = name;
        entry.value = value;
    } else {
        let entry_bytes = spread_key_map_bytes(units.len())?
            .checked_add(std::mem::size_of::<OwnEntry>() as u64)
            .ok_or_else(|| crate::runtime::host::fatal_host_error("spread buffer overflow"))?;
        host_memory.grow(limits, entry_bytes)?;
        let pos = entries.len();
        entries
            .try_reserve(1)
            .map_err(crate::runtime::host::fatal_host_error)?;
        index
            .try_reserve(1)
            .map_err(crate::runtime::host::fatal_host_error)?;
        index.insert(units, pos);
        entries.push(OwnEntry {
            position: pos,
            integer,
            name,
            value,
        });
    }
    Ok(())
}

fn insert_method_entry(
    limits: &crate::runtime::limits::TenantLimits,
    host_memory: &mut crate::runtime::limits::HostBytes,
    entries: &mut Vec<MethodEntry>,
    index: &mut std::collections::HashMap<Vec<u16>, usize>,
    units: Vec<u16>,
    name: Val,
    value: Val,
) -> wasmtime::Result<()> {
    if let Some(&pos) = index.get(&units)
        && let Some(entry) = entries.get_mut(pos)
    {
        entry.name = name;
        entry.value = value;
    } else {
        let key_bytes = units
            .len()
            .checked_mul(std::mem::size_of::<u16>())
            .ok_or_else(|| crate::runtime::host::fatal_host_error("spread key buffer overflow"))?;
        let entry_bytes = spread_key_map_bytes(units.len())?
            .checked_add(key_bytes as u64)
            .and_then(|n| n.checked_add(std::mem::size_of::<MethodEntry>() as u64))
            .ok_or_else(|| crate::runtime::host::fatal_host_error("spread buffer overflow"))?;
        host_memory.grow(limits, entry_bytes)?;
        let mut units_copy = Vec::new();
        units_copy
            .try_reserve_exact(units.len())
            .map_err(crate::runtime::host::fatal_host_error)?;
        units_copy.extend_from_slice(&units);
        let pos = entries.len();
        entries
            .try_reserve(1)
            .map_err(crate::runtime::host::fatal_host_error)?;
        index
            .try_reserve(1)
            .map_err(crate::runtime::host::fatal_host_error)?;
        index.insert(units, pos);
        entries.push(MethodEntry {
            units: units_copy,
            name,
            value,
        });
    }
    Ok(())
}

/// `value` as an object an object type's field reads can take. `{}` holds
/// any value, and TypeScript lets it into a type whose fields are all
/// optional; JavaScript then reads a primitive's fields through a wrapper
/// object and finds none of an exotic object's (a `Map`, a function) own. A
/// plain object or class instance stays itself; any other value becomes a
/// fresh object of its index entries (a string's or array's) or none.
fn to_object(caller: &mut Caller<'_, StoreData>, value: &Val) -> wasmtime::Result<Val> {
    if is_kept_as_object(caller, value)? {
        return Ok(*value);
    }
    let none = Val::AnyRef(None);
    spread(caller, &none, value, &none, &none)
}

/// Whether object-type field reads take `value` as it is: `null` or
/// `undefined` (read through an optional chain), or a plain object, which
/// class and error instances extend.
fn is_kept_as_object(caller: &mut Caller<'_, StoreData>, value: &Val) -> wasmtime::Result<bool> {
    if super::undefined::is_nullish(caller, value)? {
        return Ok(true);
    }
    let object_shape = intrinsic_types(&mut *caller)?.object_shape.clone();
    is_a(caller, value, &object_shape)
}

fn copy_field_name(
    caller: &mut Caller<'_, StoreData>,
    name: Val,
    present: bool,
) -> wasmtime::Result<Val> {
    let object = as_struct(caller, &name, "field name")?;
    let string = intrinsic_types(&mut *caller)?.string.clone();
    if StructType::eq(&object.ty(&*caller)?, &string) {
        return if present {
            Ok(name)
        } else {
            // A required source field may be a class's getter, or deleted
            // through an alias. The destination's static layout must not
            // recreate that property, and its type still promises it.
            promised_field_name(caller, &name)
        };
    }
    let ty = if present {
        string
    } else {
        object.ty(&*caller)?
    };
    let mut fields = vec![
        object.field(&mut *caller, 0)?,
        object.field(&mut *caller, 1)?,
        object.field(&mut *caller, 2)?,
    ];
    if !present {
        fields.push(Val::I32(0));
        if ty.fields().count() > 4 {
            fields.push(object.field(&mut *caller, 4)?);
        }
    }
    let pre = StructRefPre::new(&mut *caller, ty);
    Ok(Val::AnyRef(Some(
        StructRef::new(&mut *caller, &pre, &fields)?.to_anyref(),
    )))
}

/// Append without replacing the receiver, so every alias sees the new slot.
/// Existing indices (including class payload and guard slots) stay unchanged.
/// A fresh object with `fields` (name, value) in order, for host code that
/// hands JavaScript an object (`replace`'s named groups).
pub(crate) fn object_from_fields(
    caller: &mut Caller<'_, StoreData>,
    fields: &[(Val, Val)],
) -> wasmtime::Result<Val> {
    let empty = Val::null_any_ref();
    let object = spread(caller, &empty, &empty, &empty, &empty)?;
    for (name, value) in fields {
        insert_field(caller, &object, name, value)?;
    }
    Ok(object)
}

/// A built-in object whose properties a program can't change freely. A
/// method `Object.assign` copies from a class instance over one of the
/// object's methods, or onto `console`, is skipped, as JavaScript copies no
/// prototype member; other writes that add a property or replace a method go
/// through [`refuse_built_in_write`].
pub(super) enum BuiltIn {
    /// `console`: the runtime's own object, shared by every module, holds
    /// nothing a caller wrote, so a package's `console.log` never runs its
    /// caller's code. Unlike in JavaScript, any new property or method
    /// replacement is refused.
    Console,
    /// An instance of a built-in class (`Map`, `Set`, `RegExp`,
    /// `TextEncoder`, `TextDecoder`, a Temporal class) or of a subclass: a
    /// call runs its methods through the class's vtable, which an own
    /// property can't shadow, so a write naming one is refused rather than
    /// leave the instance with two methods of one name.
    Class(std::borrow::Cow<'static, str>),
}

/// The built-in `object` is, if it is one.
pub(super) fn built_in(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
) -> wasmtime::Result<Option<BuiltIn>> {
    if !crate::runtime::host_class::is_class_instance(caller, object)? {
        return Ok(None);
    }
    if super::console::is_console(caller, object)? {
        return Ok(Some(BuiltIn::Console));
    }
    let class = if super::map::is_map(caller, object)? {
        "Map".into()
    } else if super::set::is_set(caller, object)? {
        "Set".into()
    } else if super::regex::is_regexp(caller, object)? {
        "RegExp".into()
    } else if let Some(codec) = super::textcodec::codec_of(caller, object)? {
        codec.name().into()
    } else if let Some(class) = super::temporal::class_of(caller, object)? {
        format!("Temporal.{}", class.local()).into()
    } else {
        return Ok(None);
    };
    Ok(Some(BuiltIn::Class(class)))
}

/// Whether `key` names a method of `object`, its class's or an ancestor's.
pub(super) fn names_method(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    key: &[u16],
) -> wasmtime::Result<bool> {
    let receiver = as_struct(caller, object, "property receiver")?;
    let Some(slot) = index::lookup(caller, &receiver, key, false, false)? else {
        return Ok(false);
    };
    let name = field_array(caller, &receiver, 1)?.get(&mut *caller, slot)?;
    is_method_slot(caller, &name)
}

/// Refuse, with a `TypeError`, a new property `key` or a replacement of the
/// method `key` that the built-in `object` can't take. A write to a field the
/// object already has, a subclass's own, is not checked here.
pub(super) fn refuse_built_in_write(
    caller: &mut Caller<'_, StoreData>,
    built_in: BuiltIn,
    object: &Val,
    key: &[u16],
) -> wasmtime::Result<()> {
    let class = match built_in {
        BuiltIn::Console => {
            let property = String::from_utf16_lossy(key);
            return Err(crate::runtime::host::throw_host_error(
                caller,
                type_error(format!("Cannot assign to '{property}' of console")),
            ));
        }
        BuiltIn::Class(class) => class,
    };
    if !names_method(caller, object, key)? {
        return Ok(());
    }
    let method = String::from_utf16_lossy(key);
    Err(crate::runtime::host::throw_host_error(
        caller,
        type_error(format!(
            "Cannot assign to the method '{method}' of a {class}"
        )),
    ))
}

fn insert_field(
    caller: &mut Caller<'_, StoreData>,
    obj: &Val,
    name: &Val,
    value: &Val,
) -> wasmtime::Result<()> {
    let object = as_struct(caller, obj, "field insertion receiver")?;
    let old_names = field_array(caller, &object, 1)?;
    let old_values = field_array(caller, &object, 2)?;
    let count = index::len(caller, &object)?;
    let capacity = old_names.len(&mut *caller)?;
    let new_count = count
        .checked_add(1)
        .filter(|n| *n <= i32::MAX as u32)
        .ok_or_else(|| crate::runtime::host::range_error("object field count limit exceeded"))?;
    let name = inserted_field_name(caller, name)?;
    let (names, values, table) = if count == capacity {
        let spare = spare_slot_name(caller)?;
        let (names, values) = grow_fields(caller, &old_names, &old_values, &spare)?;
        let new_capacity = names.len(&mut *caller)?;
        let table = index::build(caller, &names, count, new_capacity)?;
        (names, values, table)
    } else {
        let table = match index::cached(caller, &object)? {
            Some(table) => table,
            None => index::build(caller, &old_names, count, capacity)?,
        };
        (old_names, old_values, table)
    };
    let bucket = index::empty_bucket(caller, &table, &name)?;
    // All fuel and allocation checks precede publication. Guard rows use the
    // backing capacity as their stride, so spare named slots need no reshuffle.
    names.set(&mut *caller, count, name)?;
    values.set(&mut *caller, count, *value)?;
    table.set(&mut *caller, bucket, Val::I32(new_count as i32))?;
    table.set(&mut *caller, 0, Val::I32(new_count as i32))?;
    table.set(&mut *caller, 1, Val::I32(1))?;
    object.set_field(&mut *caller, 1, Val::AnyRef(Some(names.to_anyref())))?;
    object.set_field(&mut *caller, 2, Val::AnyRef(Some(values.to_anyref())))?;
    object.set_field(
        &mut *caller,
        index::INDEX_FIELD,
        Val::AnyRef(Some(table.to_anyref())),
    )?;
    Ok(())
}

fn grow_fields(
    caller: &mut Caller<'_, StoreData>,
    names: &Rooted<ArrayRef>,
    values: &Rooted<ArrayRef>,
    filler: &Val,
) -> wasmtime::Result<(Rooted<ArrayRef>, Rooted<ArrayRef>)> {
    let capacity = names.len(&mut *caller)?;
    let value_len = values.len(&mut *caller)?;
    let width = capacity
        .checked_add(1)
        .ok_or_else(|| crate::runtime::host::fatal_host_error("object guard row width overflow"))?;
    let hidden = value_len
        .checked_sub(capacity)
        .filter(|n| n % width == 0)
        .ok_or_else(|| crate::runtime::host::fatal_host_error("malformed object guard rows"))?;
    let rows = hidden / width;
    let new_capacity = capacity
        .checked_mul(2)
        .map(|n| n.max(8))
        .filter(|n| *n < i32::MAX as u32)
        .ok_or_else(|| crate::runtime::host::range_error("object field capacity limit exceeded"))?;
    let new_width = new_capacity + 1;
    let new_value_len = rows
        .checked_mul(new_width)
        .and_then(|n| n.checked_add(new_capacity))
        .ok_or_else(|| {
            crate::runtime::host::range_error("object payload capacity limit exceeded")
        })?;
    crate::runtime::fuel::charge(
        &mut *caller,
        crate::runtime::fuel::ELEM,
        u64::from(new_capacity)
            + u64::from(new_value_len)
            + u64::from(capacity)
            + u64::from(value_len),
    )?;
    let intr = intrinsic_types(&mut *caller)?;
    let names_pre = ArrayRefPre::new(&mut *caller, intr.field_names.clone());
    let values_pre = ArrayRefPre::new(&mut *caller, intr.object_fields.clone());
    let new_names = ArrayRef::new(&mut *caller, &names_pre, filler, new_capacity)?;
    let new_values = ArrayRef::new(&mut *caller, &values_pre, &Val::AnyRef(None), new_value_len)?;
    for slot in 0..capacity {
        let name = names.get(&mut *caller, slot)?;
        let value = values.get(&mut *caller, slot)?;
        new_names.set(&mut *caller, slot, name)?;
        new_values.set(&mut *caller, slot, value)?;
    }
    for row in 0..rows {
        let old_start = capacity + row * width;
        let new_start = new_capacity + row * new_width;
        for slot in 0..capacity {
            let guard = values.get(&mut *caller, old_start + slot)?;
            new_values.set(&mut *caller, new_start + slot, guard)?;
        }
        let context = values.get(&mut *caller, old_start + capacity)?;
        new_values.set(&mut *caller, new_start + new_capacity, context)?;
    }
    Ok((new_names, new_values))
}

fn spare_slot_name(caller: &mut Caller<'_, StoreData>) -> wasmtime::Result<Val> {
    let intr = intrinsic_types(&mut *caller)?;
    let ty = optional_field_name_type(caller.engine(), &intr)?;
    let empty = write_submilli_string_struct(caller, "")?;
    let values = [
        empty.field(&mut *caller, 0)?,
        empty.field(&mut *caller, 1)?,
        empty.field(&mut *caller, 2)?,
        Val::I32(crate::codegen::field_names::SPARE_SLOT_MARKER),
        Val::I32(0),
    ];
    let pre = StructRefPre::new(&mut *caller, ty);
    Ok(Val::AnyRef(Some(
        StructRef::new(&mut *caller, &pre, &values)?.to_anyref(),
    )))
}

/// A present inserted name also tells typed serializers that the original
/// static shape no longer describes all of this object's fields.
fn inserted_field_name(caller: &mut Caller<'_, StoreData>, name: &Val) -> wasmtime::Result<Val> {
    use wasmtime::{FieldType, Finality, Mutability, StorageType};
    // A copied method keeps its marked name: its flag never changes.
    if is_method_slot(caller, name)? {
        return Ok(*name);
    }
    let intr = intrinsic_types(&mut *caller)?;
    let mut fields: Vec<_> = intr.string.fields().collect();
    fields.push(FieldType::new(
        Mutability::Var,
        StorageType::ValType(ValType::I32),
    ));
    let ty = crate::runtime::gc_singleton::singleton_struct(
        caller.engine(),
        Finality::Final,
        Some(intr.string.clone()),
        fields,
    )?;
    let name = as_struct(caller, name, "inserted field name")?;
    let values = [
        name.field(&mut *caller, 0)?,
        name.field(&mut *caller, 1)?,
        name.field(&mut *caller, 2)?,
        Val::I32(2),
    ];
    let pre = StructRefPre::new(&mut *caller, ty);
    Ok(Val::AnyRef(Some(
        StructRef::new(&mut *caller, &pre, &values)?.to_anyref(),
    )))
}

/// The type codegen gives an optional field's name
/// (`codegen::field_names::declare_optional_name_type`): a `$string` subtype
/// with a mutable presence flag and an immutable privacy flag.
pub(crate) fn optional_field_name_type(
    engine: &wasmtime::Engine,
    intr: &crate::runtime::intrinsic_types::IntrinsicTypes,
) -> wasmtime::Result<StructType> {
    use wasmtime::{FieldType, Finality, Mutability, StorageType};
    let mut fields: Vec<_> = intr.string.fields().collect();
    fields.push(FieldType::new(
        Mutability::Var,
        StorageType::ValType(ValType::I32),
    ));
    fields.push(FieldType::new(
        Mutability::Const,
        StorageType::ValType(ValType::I32),
    ));
    crate::runtime::gc_singleton::singleton_struct(
        engine,
        Finality::Final,
        Some(intr.string.clone()),
        fields,
    )
}

/// A public optional field's name with `name`'s text, for one instance:
/// present when `present`, otherwise absent until a store marks it.
pub(crate) fn optional_field_name(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
    present: bool,
) -> wasmtime::Result<Val> {
    marked_field_name(caller, name, present, crate::codegen::field_names::PUBLIC)
}

/// The name of an absent property that the object's type promises.
fn promised_field_name(caller: &mut Caller<'_, StoreData>, name: &Val) -> wasmtime::Result<Val> {
    marked_field_name(caller, name, false, crate::codegen::field_names::PROMISED)
}

/// `name`'s text with its presence flag and the privacy flag `privacy`.
fn marked_field_name(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
    present: bool,
    privacy: i32,
) -> wasmtime::Result<Val> {
    let intr = intrinsic_types(&mut *caller)?;
    let ty = optional_field_name_type(caller.engine(), &intr)?;
    let name = as_struct(caller, name, "optional field name")?;
    let values = [
        name.field(&mut *caller, 0)?,
        name.field(&mut *caller, 1)?,
        name.field(&mut *caller, 2)?,
        Val::I32(i32::from(present)),
        Val::I32(privacy),
    ];
    let pre = StructRefPre::new(&mut *caller, ty);
    Ok(Val::AnyRef(Some(
        StructRef::new(&mut *caller, &pre, &values)?.to_anyref(),
    )))
}

/// Mark an optional field's name present, as a store to the field does. A
/// required name is always present, and an accessor's name has no flag to set.
pub(crate) fn mark_field_present(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
) -> wasmtime::Result<()> {
    let marker = as_struct(caller, name, "field name")?;
    if marker.ty(&*caller)?.fields().count() > 3
        && matches!(marker.field(&mut *caller, 3)?, Val::I32(0))
    {
        marker.set_field(&mut *caller, 3, Val::I32(1))?;
    }
    Ok(())
}

/// Whether `object` has the property `name`, as JavaScript's `in` answers it:
/// a present data field or an accessor.
pub(crate) fn has_property(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    name: &str,
) -> wasmtime::Result<bool> {
    let key = crate::runtime::host::write_submilli_string_struct(caller, name)?;
    dynamic::has(caller, object, &Val::AnyRef(Some(key.to_anyref())))
}

/// `object[name]` as JavaScript reads it: a data field, a getter's result, or
/// `undefined` when the object has neither.
pub(crate) async fn read_property(
    caller: &mut Caller<'_, StoreData>,
    object: &Val,
    name: &str,
) -> wasmtime::Result<Val> {
    let key = crate::runtime::host::write_submilli_string_struct(caller, name)?;
    dynamic::get_property(
        caller,
        object,
        &Val::AnyRef(Some(key.to_anyref())),
        dynamic::Visibility::IncludePrivate,
    )
    .await
}

pub(crate) fn field_was_inserted(
    caller: &mut Caller<'_, StoreData>,
    name: &Val,
) -> wasmtime::Result<bool> {
    let name = as_struct(caller, name, "field name")?;
    let string = intrinsic_types(&mut *caller)?.string.clone();
    if StructType::eq(&name.ty(&*caller)?, &string) {
        return Ok(false);
    }
    Ok(matches!(name.field(&mut *caller, 3)?, Val::I32(2)))
}

/// The compiler marks omitted object-rest property names with non-null mask slots.
fn spread_omitted_fields(
    caller: &mut Caller<'_, StoreData>,
    mask: &Val,
) -> wasmtime::Result<std::collections::BTreeSet<Vec<u16>>> {
    let mut omitted = std::collections::BTreeSet::new();
    if let Some((names, values)) = shape_arrays(caller, mask)? {
        for index in 0..field_count(caller, mask)? {
            if !matches!(values.get(&mut *caller, index)?, Val::AnyRef(None)) {
                let name = names.get(&mut *caller, index)?;
                omitted.insert(read_string_units(caller, &name, FIELD_NAME)?);
            }
        }
    }
    Ok(omitted)
}

fn has_own(caller: &mut Caller<'_, StoreData>, obj: &Val, key: &Val) -> wasmtime::Result<bool> {
    if super::undefined::is_nullish(caller, obj)? {
        // ToObject throws a `TypeError` for `null` and `undefined`.
        return Err(type_error("Object.hasOwn called on null or undefined"));
    }
    let target = read_string_units(caller, key, FIELD_NAME)?;
    if "length".encode_utf16().eq(target.iter().copied()) && super::value::is_callable(caller, obj)?
    {
        return Ok(!super::closure::length_is_deleted(caller, obj)?);
    }
    if super::array::has_template_raw(caller, obj, &target)? {
        return Ok(true);
    }
    let regex_match = intrinsic_types(&mut *caller)?.regex_match_box.clone();
    if is_a(caller, obj, &regex_match)? {
        for name in ["index", "input", "groups"] {
            if name.encode_utf16().eq(target.iter().copied()) {
                let object = as_struct(caller, obj, "match array")?;
                return super::regex::match_metadata_present(caller, &object, name);
            }
        }
    }
    if let Some(len) = byte_len(caller, obj)? {
        // Its `length` is a getter of the prototype.
        return Ok(integer_key(&target).is_some_and(|index| index < len));
    }
    if let Some(len) = indexed_len(caller, obj)? {
        let length: Vec<u16> = "length".encode_utf16().collect();
        return Ok(target == length || integer_key(&target).is_some_and(|index| index < len));
    }
    let Some((names, values)) = shape_arrays(caller, obj)? else {
        return Ok(false);
    };
    let Some(slot) = find_data_slot(caller, obj, &target)? else {
        return Ok(false);
    };
    let name = names.get(&mut *caller, slot)?;
    let value = values.get(&mut *caller, slot)?;
    Ok(field_is_present(caller, &name, &value)?
        && !is_method_slot(caller, &name)?
        && !is_protocol_slot(caller, &name)?)
}

/// SameValue on two `f64` bit patterns: any NaN equals any NaN (Wasm arithmetic
/// varies sign/payload bits), otherwise exact bit equality — which separates
/// `+0` from `-0` and compares ordinary values exactly.
fn same_value_bits(a: u64, b: u64) -> bool {
    (f64::from_bits(a).is_nan() && f64::from_bits(b).is_nan()) || a == b
}

fn boxed_number_bits(caller: &mut Caller<'_, StoreData>, val: &Val) -> wasmtime::Result<u64> {
    let st = as_struct(caller, val, "Object.is operand")?;
    match st.field(&mut *caller, 1)? {
        Val::F64(bits) => Ok(bits),
        other => Err(wasmtime::Error::msg(format!(
            "Object.is: boxed number payload is {other:?}, not f64"
        ))),
    }
}

async fn same_value(
    caller: &mut Caller<'_, StoreData>,
    a: &Val,
    b: &Val,
) -> wasmtime::Result<bool> {
    let (a_ref, b_ref) = match (a, b) {
        (Val::AnyRef(None), Val::AnyRef(None)) => return Ok(true),
        (Val::AnyRef(Some(_)), Val::AnyRef(None)) | (Val::AnyRef(None), Val::AnyRef(Some(_))) => {
            return Ok(false);
        }
        (Val::AnyRef(Some(a_ref)), Val::AnyRef(Some(b_ref))) => (a_ref, b_ref),
        // The host signature takes two `(ref null $Object)` operands.
        _ => {
            return Err(crate::runtime::host::fatal_host_error(
                "Object.is: operand is not a reference",
            ));
        }
    };
    // The number arm must run before vtable dispatch: the boxed-number `equals`
    // slot is `===` (`0 === -0`, `NaN !== NaN`), while SameValue distinguishes
    // both.
    let boxed_number = intrinsic_types(&mut *caller)?.boxed_number.clone();
    if is_a(caller, a, &boxed_number)? && is_a(caller, b, &boxed_number)? {
        let (a_bits, b_bits) = (boxed_number_bits(caller, a)?, boxed_number_bits(caller, b)?);
        return Ok(same_value_bits(a_bits, b_bits));
    }
    if Rooted::ref_eq(&*caller, a_ref, b_ref)? {
        return Ok(true);
    }
    // Objects and arrays are the same value only as one reference.
    if !compares_by_equals(caller, a)? {
        return Ok(false);
    }
    match dispatch_vtable_slot(caller, a, 2, std::slice::from_ref(b)).await? {
        Val::I32(v) => Ok(v != 0),
        other => Err(wasmtime::Error::msg(format!(
            "Object.is: equals returned {other:?}, expected i32"
        ))),
    }
}

/// Whether two distinct references to values like `value` can still be the same
/// value, which their `equals` slot decides: a string, boolean or bigint is a
/// primitive held behind a reference, and a function coerced to another
/// signature is wrapped in an adapter that `equals` sees through.
fn compares_by_equals(caller: &mut Caller<'_, StoreData>, value: &Val) -> wasmtime::Result<bool> {
    let intrinsics = intrinsic_types(&mut *caller)?;
    let kinds = [
        &intrinsics.string,
        &intrinsics.boxed_boolean,
        &intrinsics.bigint,
        &intrinsics.closure,
    ];
    for ty in kinds {
        if is_a(caller, value, ty)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    delete::install(linker)?;
    dynamic::install(linker)?;
    let engine = linker.engine().clone();
    let intr = build_intrinsic_types(&engine)?;
    let obj = ValType::Ref(RefType::new(
        true,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    let string = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intrinsic_string_type(&engine)?),
    ));
    let array = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intrinsic_array_type(&engine)?),
    ));
    let boolean = ValType::I32;
    let ft = |params: Vec<ValType>, results: Vec<ValType>| FuncType::new(&engine, params, results);

    for kind in [Enumerate::Keys, Enumerate::Values, Enumerate::Entries] {
        register_host_fn(
            linker,
            MODULE_NAME,
            ctor_key(kind.method()),
            ft(vec![obj.clone()], vec![array.clone()]),
            move |caller, params, results| {
                *abi_result(results, 0)? = enumerate(caller, abi_arg(params, 0)?, kind)?;
                Ok(())
            },
        )?;
    }

    for method in ["assign", "groupBy"] {
        register_host_fn_async(
            linker,
            MODULE_NAME,
            ctor_key(method),
            ft(
                vec![
                    obj.clone(),
                    if method == "assign" {
                        ValType::Ref(RefType::new(
                            false,
                            HeapType::ConcreteStruct(intrinsic_array_type(&engine)?),
                        ))
                    } else {
                        obj.clone()
                    },
                ],
                vec![if method == "assign" {
                    obj.clone()
                } else {
                    ValType::Ref(RefType::new(
                        false,
                        HeapType::ConcreteStruct(intr.object.clone()),
                    ))
                }],
            ),
            move |caller, params, results| {
                Box::pin(async move {
                    let first = abi_arg(params, 0)?;
                    let second = abi_arg(params, 1)?;
                    *abi_result(results, 0)? = match method {
                        "assign" => assign::assign(caller, first, second).await?,
                        "groupBy" => group_by::group_by(caller, first, second).await?,
                        _ => {
                            return Err(crate::runtime::host::fatal_host_error(
                                "invalid object static dispatch",
                            ));
                        }
                    };
                    Ok(())
                })
            },
        )?;
    }

    register_host_fn_async(
        linker,
        MODULE_NAME,
        ctor_key("fromEntries"),
        ft(
            vec![obj.clone()],
            vec![ValType::Ref(RefType::new(
                false,
                HeapType::ConcreteStruct(intr.object.clone()),
            ))],
        ),
        |caller, params, results| {
            Box::pin(async move {
                *abi_result(results, 0)? =
                    from_entries::from_entries(caller, abi_arg(params, 0)?).await?;
                Ok(())
            })
        },
    )?;

    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("hasOwn"),
        ft(vec![obj.clone(), string.clone()], vec![boolean.clone()]),
        |caller, params, results| {
            *abi_result(results, 0)? = Val::I32(i32::from(has_own(
                caller,
                abi_arg(params, 0)?,
                abi_arg(params, 1)?,
            )?));
            Ok(())
        },
    )?;

    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("#insertField"),
        ft(vec![obj.clone(), string, obj.clone()], vec![]),
        |caller, params, _| {
            let key = read_string_units(caller, abi_arg(params, 1)?, FIELD_NAME)?;
            if let Some(built_in) = built_in(caller, abi_arg(params, 0)?)? {
                refuse_built_in_write(caller, built_in, abi_arg(params, 0)?, &key)?;
            }
            insert_field(
                caller,
                abi_arg(params, 0)?,
                abi_arg(params, 1)?,
                abi_arg(params, 2)?,
            )
        },
    )?;

    let structural_object = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("#spread"),
        ft(
            vec![obj.clone(), obj.clone(), obj.clone(), obj.clone()],
            vec![structural_object],
        ),
        |caller, params, results| {
            *abi_result(results, 0)? = spread(
                caller,
                abi_arg(params, 0)?,
                abi_arg(params, 1)?,
                abi_arg(params, 2)?,
                abi_arg(params, 3)?,
            )?;
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("#toObject"),
        ft(vec![obj.clone()], vec![obj.clone()]),
        |caller, params, results| {
            *abi_result(results, 0)? = to_object(caller, abi_arg(params, 0)?)?;
            Ok(())
        },
    )?;
    register_host_fn_async(
        linker,
        MODULE_NAME,
        ctor_key("#toJson"),
        ft(
            vec![obj.clone()],
            vec![ValType::Ref(RefType::new(
                false,
                HeapType::ConcreteStruct(intr.string.clone()),
            ))],
        ),
        |caller, params, results| {
            Box::pin(async move {
                let intr = intrinsic_types(&mut *caller)?;
                *abi_result(results, 0)? = super::vtable::object_to_json(
                    caller,
                    abi_arg(params, 0)?,
                    &intr.raw_string,
                    &intr.string,
                )
                .await?;
                Ok(())
            })
        },
    )?;
    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("#classValue"),
        ft(
            vec![
                ValType::Ref(RefType::new(
                    false,
                    HeapType::ConcreteStruct(intr.string.clone()),
                )),
                obj.clone(),
            ],
            vec![obj.clone()],
        ),
        |caller, params, results| {
            *abi_result(results, 0)? =
                static_value::class_value(caller, abi_arg(params, 0)?, abi_arg(params, 1)?)?;
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        MODULE_NAME,
        ctor_key("#staticValue"),
        ft(
            vec![ValType::Ref(RefType::new(
                false,
                HeapType::ConcreteStruct(intr.string.clone()),
            ))],
            vec![obj.clone()],
        ),
        |caller, params, results| {
            *abi_result(results, 0)? = static_value::static_value(caller, abi_arg(params, 0)?)?;
            Ok(())
        },
    )?;
    register_host_fn_async(
        linker,
        MODULE_NAME,
        ctor_key("is"),
        ft(vec![obj.clone(), obj], vec![boolean]),
        |caller, params, results| {
            Box::pin(async move {
                *abi_result(results, 0)? = Val::I32(i32::from(
                    same_value(caller, abi_arg(params, 0)?, abi_arg(params, 1)?).await?,
                ));
                Ok(())
            })
        },
    )
}

pub fn declare(defs: &mut PackageDeclaration) {
    delete::declare(defs);
    dynamic::declare(defs);
    declare_method(
        defs,
        "#toJson",
        ctor_key("#toJson"),
        vec![Param::new("object", Type::Unknown)],
        Type::String,
    );
    // Compiler-only helper: a `{}` value as the object an object type reads.
    declare_method(
        defs,
        "#toObject",
        ctor_key("#toObject"),
        vec![Param::new("value", Type::Unknown)],
        Type::Unknown,
    );
    // Compiler-only helper: the value a static-dispatch binding reads as.
    declare_method(
        defs,
        "#staticValue",
        ctor_key("#staticValue"),
        vec![Param::new("tag", Type::String)],
        Type::Unknown,
    );
    // Compiler-only helper: the value a class read as a value (`ClassValue`)
    // is, given the class's mangled name and a closure that constructs it.
    declare_method(
        defs,
        "#classValue",
        ctor_key("#classValue"),
        vec![
            Param::new("class", Type::String),
            Param::new("construct", Type::Unknown),
        ],
        Type::Unknown,
    );
    declare_method(
        defs,
        "#insertField",
        ctor_key("#insertField"),
        vec![
            Param::new("object", Type::Unknown),
            Param::new("name", Type::String),
            Param::new("value", Type::Unknown),
        ],
        Type::Void,
    );
    // Compiler-only helper: deliberately absent from ObjectConstructor's public surface.
    declare_method(
        defs,
        "#spread",
        ctor_key("#spread"),
        vec![
            Param::new("target", Type::Unknown),
            Param::new("source", Type::Unknown),
            Param::new("shape", Type::Unknown),
            Param::new("mask", Type::Unknown),
        ],
        // Lowers to the non-null `$ObjectShape` the host function returns.
        Type::any_object(),
    );
    // `Dispatch::Static` drops the constructor receiver, so no receiver param.
    // Types mirror the prelude MethodSigs: `Type::Array`/`Type::Tuple` lower to
    // `(ref $Array)`, matching the registered FuncTypes above.
    let obj = || Param::new("obj", Type::Unknown);
    declare_method(
        defs,
        "keys",
        ctor_key("keys"),
        vec![obj()],
        Type::Array(Box::new(Type::String)),
    );
    declare_method(
        defs,
        "values",
        ctor_key("values"),
        vec![obj()],
        listed_value(Type::Unknown),
    );
    declare_method(
        defs,
        "entries",
        ctor_key("entries"),
        vec![obj()],
        listed_entry(Type::Unknown),
    );
    declare_method(
        defs,
        "assign",
        ctor_key("assign"),
        assign_params(),
        Type::TypeVar("T".into()),
    );
    declare_method(
        defs,
        "groupBy",
        ctor_key("groupBy"),
        vec![
            Param::new("items", Type::Unknown),
            Param::new("keySelector", Type::Unknown),
        ],
        group_by_output(),
    );
    declare_method(
        defs,
        "fromEntries",
        ctor_key("fromEntries"),
        vec![Param::new("entries", from_entries_input())],
        from_entries_output(),
    );
    declare_method(
        defs,
        "hasOwn",
        ctor_key("hasOwn"),
        vec![obj(), Param::new("key", Type::String)],
        Type::Boolean,
    );
    declare_method(
        defs,
        "is",
        ctor_key("is"),
        vec![
            Param::new("a", Type::Unknown),
            Param::new("b", Type::Unknown),
        ],
        Type::Boolean,
    );
}

/// `{ [s: string]: T } | ArrayLike<T>`, what TypeScript's `Object.values` and
/// `Object.entries` infer their values' type from. The signature is `readonly`
/// here: they only read, so an object held at several value types passes too.
fn enumerable_of(value: Type) -> Type {
    let record = Type::Object {
        fields: std::collections::BTreeMap::new(),
        index: Some(crate::IndexSignature {
            string_keyof_includes_number: false,
            key: Box::new(Type::String),
            value: Box::new(value.clone()),
            readonly: true,
        }),
        more_indexes: Vec::new(),
    };
    let array_like = crate::runtime::prelude::array::array_like_of(value);
    Type::union(vec![record, array_like])
}

/// The overload of `Object.values` and `Object.entries` for an argument whose
/// values have no common type, returning `ret`.
fn any_enumeration(ret: Type) -> crate::MethodOverload {
    crate::MethodOverload {
        generics: Default::default(),
        params: vec![Param::new("obj", Type::empty_object())],
        ret,
        predicate: None,
    }
}

fn listed_value(value: Type) -> Type {
    Type::Array(Box::new(value))
}

fn listed_entry(value: Type) -> Type {
    Type::Array(Box::new(Type::tuple(vec![Type::String, value])))
}

fn assign_params() -> Vec<Param> {
    vec![
        Param::new("target", Type::TypeVar("T".into())),
        Param::rest("sources", Type::Array(Box::new(Type::Unknown))),
    ]
}

fn group_by_params() -> Vec<Param> {
    let element = Type::TypeVar("T".into());
    vec![
        Param::new(
            "items",
            Type::union(vec![
                Type::Readonly(Box::new(Type::Array(Box::new(element.clone())))),
                Type::prelude_interface("Iterable", vec![element.clone()]),
                Type::prelude_interface("Iterator", vec![element.clone()]),
            ]),
        ),
        Param::new(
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

fn group_by_output() -> Type {
    Type::Object {
        more_indexes: Vec::new(),
        fields: std::collections::BTreeMap::new(),
        index: Some(crate::types::IndexSignature {
            string_keyof_includes_number: false,
            key: Box::new(crate::Type::String),
            value: Box::new(Type::Array(Box::new(Type::TypeVar("T".into())))),
            readonly: false,
        }),
    }
}

fn from_entries_input() -> Type {
    let entry = Type::Readonly(Box::new(Type::Tuple(
        vec![
            Type::union(vec![Type::String, Type::Number]),
            Type::TypeVar("T".to_string()),
        ]
        .into(),
    )));
    Type::union(vec![
        Type::Readonly(Box::new(Type::Array(Box::new(entry.clone())))),
        Type::prelude_interface("Iterable".to_string(), vec![entry.clone()]),
        Type::prelude_interface("Iterator".to_string(), vec![entry]),
    ])
}

fn from_entries_output() -> Type {
    Type::Object {
        more_indexes: Vec::new(),
        fields: std::collections::BTreeMap::new(),
        index: Some(crate::types::IndexSignature {
            string_keyof_includes_number: false,
            key: Box::new(crate::Type::String),
            value: Box::new(Type::TypeVar("T".to_string())),
            readonly: false,
        }),
    }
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
        "Object".to_string(),
        TypeSymbol {
            name: "Object".to_string(),
            mangled_name: crate::mangle::prelude("Object"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Interface { extends: Vec::new(), index: None, more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::from([
                    (
                        "toString".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: Vec::new(),
                            ret: Type::String,
                            predicate: None,
                            doc: doc("/** Returns `\"[object Object]\"`. */"),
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
                                "/** Returns the JSON representation of this object — `\"{\"` + `\"key\":value-json` pairs joined with `\",\"` + `\"}\"`. Field iteration order matches the type's struct layout. */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                ]),
                properties: BTreeMap::new(),
                // Object opts OUT of direct dispatch — `obj.toString()`
                // and `obj.toJson()` route through the per-shape vtable
                // (slots 0 / 1). Each user-object shape generates its
                // own per-type body.
                call: None,
                construct: None,
                dispatch: Dispatch::VTable,
                doc: doc("/** Universal base type for every object shape. */"),
            },
            type_only: false,
        },
    );
    defs.types.insert(
        "ObjectConstructor".to_string(),
        TypeSymbol {
            name: "ObjectConstructor".to_string(),
            mangled_name: crate::mangle::prelude("ObjectConstructor"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Interface { extends: Vec::new(), index: None, more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::from([
                    (
                        "keys".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::new("obj", Type::Unknown)],
                            ret: Type::Array(Box::new(Type::String)),
                            predicate: None,
                            doc: doc(
                                "/**\n * Returns the object's field names in canonical sorted order (the same order JSON output uses).\n * An omitted optional field is not listed; one set to `undefined` or `null` is. A string, an array or a `Uint8Array` lists its indices; other non-object values yield `[]`; `null` or `undefined` throws a catchable `TypeError`.\n * @param obj The object to enumerate.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "values".to_string(),
                        MethodSig { overloads: vec![any_enumeration(listed_value(Type::Unknown))],
                            optional: false,
                            generics: crate::GenericParameters::unconstrained(vec!["T".into()]),
                            params: vec![Param::new("obj", enumerable_of(Type::TypeVar("T".into())))],
                            ret: listed_value(Type::TypeVar("T".into())),
                            predicate: None,
                            doc: doc(
                                "/**\n * Returns the object's field values, aligned with `Object.keys` order. They keep the value type of a record or index signature, the field types of an object type (an optional field adds `undefined`), or the element type of an array or string. They are `unknown` for an interface without an index signature, a class-instance argument, a union of unrelated value types, or values a run-time check can't verify (class instances, interfaces with methods, type parameters) — narrow with `typeof` / `as`.\n * A string, an array or a `Uint8Array` lists its elements; other non-object values yield `[]`; `null` or `undefined` throws a catchable `TypeError`. A field holding a value outside its declared type throws a `TypeError`.\n * @param obj The object to enumerate.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "entries".to_string(),
                        MethodSig { overloads: vec![any_enumeration(listed_entry(Type::Unknown))],
                            optional: false,
                            generics: crate::GenericParameters::unconstrained(vec!["T".into()]),
                            params: vec![Param::new("obj", enumerable_of(Type::TypeVar("T".into())))],
                            ret: listed_entry(Type::TypeVar("T".into())),
                            predicate: None,
                            doc: doc(
                                "/**\n * Returns `[name, value]` pairs in canonical sorted key order. The values are typed as `Object.values` types them.\n * A string, an array or a `Uint8Array` lists its indices and elements; other non-object values yield `[]`; `null` or `undefined` throws a catchable `TypeError`.\n * @param obj The object to enumerate.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    ("assign".into(), {
                        let assign_generics = |extras: &[&str]| crate::GenericParameters {
                            names: std::iter::once("T")
                                .chain(extras.iter().copied())
                                .map(String::from)
                                .collect(),
                            constraints: Box::new(BTreeMap::from([(
                                "T".to_string(),
                                Type::empty_object(),
                            )])),
                            defaults: Box::default(),
                        };
                        let tv = |name: &str| Type::TypeVar(name.to_string());
                        MethodSig {
                            overloads: vec![
                                crate::MethodOverload {
                                    generics: assign_generics(&["U", "V"]),
                                    params: vec![
                                        Param::new("target", tv("T")),
                                        Param::new("source1", tv("U")),
                                        Param::new("source2", tv("V")),
                                    ],
                                    ret: Type::intersection(vec![tv("T"), tv("U"), tv("V")]),
                                    predicate: None,
                                },
                                crate::MethodOverload {
                                    generics: assign_generics(&["U", "V", "W"]),
                                    params: vec![
                                        Param::new("target", tv("T")),
                                        Param::new("source1", tv("U")),
                                        Param::new("source2", tv("V")),
                                        Param::new("source3", tv("W")),
                                    ],
                                    ret: Type::intersection(vec![
                                        tv("T"),
                                        tv("U"),
                                        tv("V"),
                                        tv("W"),
                                    ]),
                                    predicate: None,
                                },
                                crate::MethodOverload {
                                    generics: Default::default(),
                                    params: vec![
                                        Param::new("target", Type::NonPrimitive),
                                        Param::rest(
                                            "sources",
                                            Type::Array(Box::new(Type::Unknown)),
                                        ),
                                    ],
                                    ret: Type::Unknown,
                                    predicate: None,
                                },
                            ],
                            optional: false,
                            generics: assign_generics(&["U"]),
                            params: vec![
                                Param::new("target", tv("T")),
                                Param::new("source", tv("U")),
                            ],
                            ret: Type::intersection(vec![tv("T"), tv("U")]),
                            predicate: None,
                            doc: doc("/** Copies own enumerable values from sources to the original target, in source order. Nullish sources are ignored. */"),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        }
                    }),
                    ("groupBy".into(), MethodSig { overloads: Vec::new(),
                        optional: false, generics: crate::GenericParameters::unconstrained(vec!["K".into(), "T".into()]), params: group_by_params(),
                        ret: group_by_output(), predicate: None,
                        doc: doc("/** Groups iterable elements by the callback's property key. The callback receives the element and its index; missing groups read as undefined. */"),
                        private_name: false,
                        abstract_member: false,
                        inherited_from: None,
                        reads_this: false,
                    }),
                    (
                        "fromEntries".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: crate::GenericParameters::unconstrained(vec!["T".to_string()]),
                            params: vec![Param::new("entries", from_entries_input())],
                            ret: from_entries_output(),
                            predicate: None,
                            doc: doc(
                                "/** Creates a string-keyed object from entry pairs. Later entries replace earlier values with the same key. Numeric keys are converted to strings. Object.keys preserves entry insertion order; JSON output uses canonical key order. */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "hasOwn".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![
                                Param::new("obj", Type::Unknown),
                                Param::new("key", Type::String),
                            ],
                            ret: Type::Boolean,
                            predicate: None,
                            doc: doc(
                                "/**\n * Returns `true` when `obj` has a field named `key`: an omitted optional field answers `false`, one holding `undefined` answers `true`. Non-object values have no fields; `null` or `undefined` throws a catchable `TypeError`.\n * @param obj The object to test.\n * @param key The field name.\n */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "is".to_string(),
                        MethodSig { overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![
                                Param::new("a", Type::Unknown),
                                Param::new("b", Type::Unknown),
                            ],
                            ret: Type::Boolean,
                            predicate: None,
                            doc: doc(
                                "/**\n * SameValue comparison: like `===` but `Object.is(NaN, NaN)` is `true` and `Object.is(0, -0)` is `false`.\n * Two objects or arrays are the same value only when they are one object, while `===` compares them by structure.\n */",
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
                dispatch: Dispatch::Static,
                doc: doc(
                    "/** Constructor object for `Object` — the enumeration statics (`keys`/`values`/`entries`/`hasOwn`), `assign`, `fromEntries`, `groupBy` and `is`. Accessed via the global `Object` binding. */",
                ),
            },
            type_only: false,
        },
    );

    defs.values.insert(
        "Object".to_string(),
        ValueSymbol {
            name: "Object".to_string(),
            mangled_name: crate::mangle::prelude("Object"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: Type::prelude_interface("ObjectConstructor".to_string(), Vec::new()),
                doc: doc(
                    "/** The `Object` namespace — `Object.keys(o)`, `Object.values(o)`, `Object.entries(o)`, `Object.assign(target, ...sources)`, `Object.fromEntries(entries)`, `Object.groupBy(items, callback)`, `Object.hasOwn(o, k)`, `Object.is(a, b)`. */",
                ),
            },
            type_only: false,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::{optional_field_name_type, same_value_bits};

    #[test]
    fn same_value_bit_rules() {
        assert!(same_value_bits(f64::NAN.to_bits(), (-f64::NAN).to_bits()));
        assert!(!same_value_bits(0f64.to_bits(), (-0f64).to_bits()));
        assert!(same_value_bits((-0f64).to_bits(), (-0f64).to_bits()));
        assert!(same_value_bits(1.5f64.to_bits(), 1.5f64.to_bits()));
        assert!(!same_value_bits(1f64.to_bits(), 2f64.to_bits()));
    }

    /// The host's optional field name must canonically equal the type codegen
    /// declares, or a guest store would not mark a host-made name present.
    #[test]
    fn optional_field_name_type_matches_codegen() {
        use wasm_encoder::{
            ConstExpr, ExportKind, ExportSection, GlobalSection, GlobalType, HeapType, Module,
            RefType, TypeSection, ValType,
        };
        let mut config = wasmtime::Config::new();
        config.wasm_gc(true);
        config.wasm_function_references(true);
        let engine = wasmtime::Engine::new(&config).unwrap();
        let intr = crate::runtime::intrinsic_types::build_intrinsic_types(&engine).unwrap();
        let host = optional_field_name_type(&engine, &intr).unwrap();

        let mut types = TypeSection::new();
        let intrinsics = crate::codegen::intrinsics::declare_intrinsic_types(&mut types);
        let mut symbols = crate::codegen::symbol_table::SymbolTable::default();
        let mut next_type_idx = crate::codegen::intrinsics::INTRINSIC_TYPE_COUNT;
        crate::codegen::field_names::declare_optional_name_type(
            &mut types,
            &mut symbols,
            &mut next_type_idx,
            intrinsics,
        )
        .unwrap();
        let name_type = symbols.optional_field_name_type().unwrap();
        let mut globals = GlobalSection::new();
        globals.global(
            GlobalType {
                val_type: ValType::Ref(RefType {
                    nullable: true,
                    heap_type: HeapType::Concrete(name_type),
                }),
                mutable: false,
                shared: false,
            },
            &ConstExpr::ref_null(HeapType::Concrete(name_type)),
        );
        let mut exports = ExportSection::new();
        exports.export("name", ExportKind::Global, 0);
        let mut module = Module::new();
        module.section(&types);
        module.section(&globals);
        module.section(&exports);

        let module = wasmtime::Module::new(&engine, module.finish()).unwrap();
        let recovered = module
            .get_export("name")
            .unwrap()
            .global()
            .unwrap()
            .content()
            .as_ref()
            .map(|r| r.heap_type().clone())
            .unwrap()
            .as_concrete_struct()
            .unwrap()
            .clone();
        assert!(wasmtime::StructType::eq(&host, &recovered));
    }
}
