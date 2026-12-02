//! The submilli `Set<T>`: a prelude class whose methods the host implements.
//!
//! Mirrors `Map` (`super::map`) with a single `elements` array instead of
//! separate `keys`/`values`. A `Set` is an ordinary class instance whose
//! internal slot `[[SetData]]`, a private field at payload slot 0, holds the
//! state: `$SetBacking { vtable, elements, size, order, order_len, hashes,
//! order_positions }`. It uses the same open-addressing probe, insertion-order
//! ledger, tombstones, resize, and compaction. Storage stays in the GC heap;
//! host fns drive the logic through the struct ABI.
//!
//! Elements hash and compare through the object vtable — slot 3 (`hash`) and
//! slot 2 (`equals`) via [`dispatch_vtable_slot`] — so `add`/`has`/`delete` (and
//! the algebra/relation ops that probe through them) are async; `size`/`clear`
//! and iterator construction stay sync. The tombstone sentinel
//! ([`host_map_tombstone`]) is shared with `Map`, as are cached bucket hashes
//! and reverse ledger positions for resize and indexed deletion.

use crate::runtime::host::{abi_arg, abi_result};
mod install;

pub use install::install;
pub(crate) use install::{declare_types, install_class};

use wasmtime::{
    ArrayRef, ArrayRefPre, Caller, FieldType, Finality, Mutability, RefType, Rooted, StorageType,
    StructRef, StructRefPre, StructType, Val, ValType,
};

use crate::runtime::StoreData;
use crate::runtime::fuel;
use crate::runtime::gc_singleton::singleton_struct;
use crate::runtime::host::{host_map_tombstone, host_object_vtable, write_submilli_array_struct};
use crate::runtime::host_class::HostClass;
use crate::runtime::intrinsic_types::{IntrinsicTypes, intrinsic_types};
use crate::runtime::prelude::closure::{self, Closure};
use crate::runtime::prelude::collection::{
    both_nan, decode_key, encode_key, is_null_key, probe_capacity, rehash_capacity,
};
use crate::runtime::prelude::collection::{
    is_a, iterator_result_value, object_field, read_array_vals,
};
use crate::runtime::prelude::iterator::{
    IterKind, IteratorSource, IteratorTag, build_iterator, iter_done, iter_yield,
    next_closure_type, shared_next,
};
use crate::runtime::prelude::keep::KeptValue;
use crate::runtime::prelude::ledger::{
    LedgerCursor, LedgerFields, forward_cleared, forward_rehashed,
};
use crate::runtime::prelude::map::raw_index_array_type;
use crate::runtime::prelude::vtable::dispatch_vtable_slot;

/// The set's initial bucket capacity (must stay a power of two for the
/// `& (cap - 1)` probe mask).
const INITIAL_CAPACITY: i32 = 8;

// ---------------------------------------------------------------------------
// Backing type (shared with codegen via WasmGC canonicalization)
// ---------------------------------------------------------------------------

/// `$SetBacking` — a non-final `$Object` subtype
/// `{ vtable, elements, size, order, order_len, hashes, order_positions }`, mirroring
/// `declare_intrinsic_types` in codegen. Built as a singleton so it
/// canonicalizes to the same engine type the guest's `ref.cast` targets.
/// [`set_backing_matches_codegen`] pins the agreement.
pub(crate) fn set_backing_struct(
    engine: &wasmtime::Engine,
    intr: &IntrinsicTypes,
) -> wasmtime::Result<StructType> {
    let imm = Mutability::Const;
    let mutv = Mutability::Var;
    let raw_index = raw_index_array_type(engine)?;
    singleton_struct(
        engine,
        Finality::NonFinal,
        Some(intr.object.clone()),
        vec![
            FieldType::new(
                imm,
                StorageType::ValType(ValType::Ref(RefType::new(
                    false,
                    intr.vtable.clone().into(),
                ))),
            ),
            FieldType::new(
                mutv,
                StorageType::ValType(ValType::Ref(RefType::new(
                    false,
                    intr.raw_array.clone().into(),
                ))),
            ),
            FieldType::new(mutv, StorageType::ValType(ValType::I32)),
            FieldType::new(
                mutv,
                StorageType::ValType(ValType::Ref(RefType::new(false, raw_index.clone().into()))),
            ),
            FieldType::new(mutv, StorageType::ValType(ValType::I32)),
            FieldType::new(
                mutv,
                StorageType::ValType(ValType::Ref(RefType::new(false, raw_index.clone().into()))),
            ),
            FieldType::new(
                mutv,
                StorageType::ValType(ValType::Ref(RefType::new(false, raw_index.into()))),
            ),
        ],
    )
}

// Field indices into `$SetBacking`.
const F_ELEMENTS: usize = 1;
const F_SIZE: usize = 2;
const F_ORDER: usize = 3;
const F_ORDER_LEN: usize = 4;
const F_HASHES: usize = 5;
const F_ORDER_POSITIONS: usize = 6;

use crate::runtime::host_class::STATE_SLOT;

/// The `Set` class of this store.
pub(crate) fn class(caller: &Caller<'_, StoreData>) -> wasmtime::Result<HostClass> {
    caller
        .data()
        .host_abi
        .as_ref()
        .map(|abi| abi.set_class.clone())
        .ok_or_else(|| crate::runtime::host::fatal_host_error("Set: prelude is not installed"))
}

/// Whether `value` is a `Set`: an instance of the class or of a subclass.
pub(crate) fn is_set(caller: &mut Caller<'_, StoreData>, value: &Val) -> wasmtime::Result<bool> {
    class(caller)?.is_instance(caller, value)
}

/// Whether `value` is a `Set` built by the class itself, whose overridable
/// methods are therefore the host's own.
pub(crate) fn is_exact_set(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
) -> wasmtime::Result<bool> {
    class(caller)?.is_exact(caller, value)
}

/// The set's state, read from the `[[SetData]]` slot of the receiver.
fn backing(caller: &mut Caller<'_, StoreData>, recv: &Val) -> wasmtime::Result<Rooted<StructRef>> {
    let instance = crate::runtime::prelude::iterator::as_struct(caller, recv, "Set receiver")?;
    let state = crate::runtime::host_class::payload_slot(caller, &instance, STATE_SLOT)?;
    let backing_type = caller
        .data()
        .host_abi
        .as_ref()
        .map(|abi| abi.set_backing_type.clone())
        .ok_or_else(|| crate::runtime::host::fatal_host_error("Set: prelude is not installed"))?;
    if let Val::AnyRef(Some(any)) = state
        && let Some(state) = any.as_struct(&mut *caller)?
        && state.matches_ty(&mut *caller, &backing_type)?
    {
        return Ok(state);
    }
    Err(crate::runtime::host::type_error(
        "a `Set` method was called on a `Set` whose constructor has not run",
    ))
}

/// Read a `$rawArray`/`$rawIndexArray` field of the backing.
fn field_array(
    caller: &mut Caller<'_, StoreData>,
    b: &Rooted<StructRef>,
    idx: usize,
) -> wasmtime::Result<Rooted<ArrayRef>> {
    match b.field(&mut *caller, idx)? {
        Val::AnyRef(Some(a)) => a.unwrap_array(&mut *caller),
        other => Err(wasmtime::Error::msg(format!(
            "Set backing field {idx} is not an array: {other:?}"
        ))),
    }
}

/// Read an i32 field (`size` / `order_len`) of the backing.
fn field_i32(
    caller: &mut Caller<'_, StoreData>,
    b: &Rooted<StructRef>,
    idx: usize,
) -> wasmtime::Result<i32> {
    match b.field(&mut *caller, idx)? {
        Val::I32(n) => Ok(n),
        other => Err(wasmtime::Error::msg(format!(
            "Set backing field {idx} is not an i32: {other:?}"
        ))),
    }
}

/// Whether `slot` is the tombstone sentinel.
fn is_tombstone(caller: &mut Caller<'_, StoreData>, slot: &Val) -> wasmtime::Result<bool> {
    let tomb = host_map_tombstone(caller)?;
    match (slot, &tomb) {
        (Val::AnyRef(Some(a)), Val::AnyRef(Some(b))) => Ok(Rooted::ref_eq(&caller, a, b)?),
        _ => Ok(false),
    }
}

fn is_null(v: &Val) -> bool {
    matches!(v, Val::AnyRef(None))
}

/// `elem.vtable.hash(elem)` (slot 3).
async fn hash(caller: &mut Caller<'_, StoreData>, elem: &Val) -> wasmtime::Result<i32> {
    if is_null_key(caller, elem)? {
        return Ok(0);
    }
    if super::undefined::is_undefined(caller, elem)? {
        return Ok(1);
    }
    match dispatch_vtable_slot(caller, elem, 3, &[]).await? {
        Val::I32(h) => Ok(h),
        other => Err(wasmtime::Error::msg(format!(
            "Set element hash returned {other:?}, expected i32"
        ))),
    }
}

/// `elem.vtable.equals(elem, slot)` (slot 2).
async fn equals(
    caller: &mut Caller<'_, StoreData>,
    elem: &Val,
    slot: &Val,
) -> wasmtime::Result<bool> {
    let left_null = is_null_key(caller, elem)?;
    let right_null = is_null_key(caller, slot)?;
    if left_null || right_null {
        return Ok(left_null && right_null);
    }
    let left_undefined = super::undefined::is_undefined(caller, elem)?;
    let right_undefined = super::undefined::is_undefined(caller, slot)?;
    if left_undefined || right_undefined {
        return Ok(left_undefined && right_undefined);
    }
    if both_nan(caller, elem, slot)? {
        return Ok(true);
    }
    match dispatch_vtable_slot(caller, elem, 2, &[*slot]).await? {
        Val::I32(b) => Ok(b != 0),
        other => Err(wasmtime::Error::msg(format!(
            "Set element equals returned {other:?}, expected i32"
        ))),
    }
}

fn index_value(
    caller: &mut Caller<'_, StoreData>,
    array: &Rooted<ArrayRef>,
    index: u32,
) -> wasmtime::Result<i32> {
    #[cfg(test)]
    {
        caller.data_mut().collection_index_reads += 1;
    }
    match array.get(&mut *caller, index)? {
        Val::I32(value) => Ok(value),
        _ => Err(crate::runtime::host::fatal_host_error(
            "Invalid collection index/hash array",
        )),
    }
}

/// A fresh `$rawArray` of `n` null slots.
fn new_raw_array(caller: &mut Caller<'_, StoreData>, n: i32) -> wasmtime::Result<Rooted<ArrayRef>> {
    let raw = intrinsic_types(&mut *caller)?.raw_array.clone();
    let pre = ArrayRefPre::new(&mut *caller, raw);
    let capacity =
        u32::try_from(n).map_err(|_| wasmtime::Error::msg("Negative collection capacity"))?;
    ArrayRef::new(&mut *caller, &pre, &Val::null_any_ref(), capacity)
}

/// A fresh `$rawIndexArray` of `n` zero slots.
fn new_index_array(
    caller: &mut Caller<'_, StoreData>,
    n: i32,
) -> wasmtime::Result<Rooted<ArrayRef>> {
    let ty = raw_index_array_type(caller.engine())?;
    let pre = ArrayRefPre::new(&mut *caller, ty);
    let capacity =
        u32::try_from(n).map_err(|_| wasmtime::Error::msg("Negative collection capacity"))?;
    ArrayRef::new(&mut *caller, &pre, &Val::I32(0), capacity)
}

// ---------------------------------------------------------------------------
// Data methods
// ---------------------------------------------------------------------------

/// `Set#add(self, value) -> self`. Resizes/compacts to keep a free slot, then
/// probes; an already-present element is a no-op, a new element takes the first
/// tombstone or empty slot and appends to the ledger.
pub(super) async fn add(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    value: &Val,
) -> wasmtime::Result<Val> {
    let encoded_key = encode_key(caller, value)?;
    let value = &encoded_key;
    let b = backing(caller, recv)?;
    let key_hash = hash(caller, value).await?;

    let size = field_i32(caller, &b, F_SIZE)?;
    let cap0 = field_array(caller, &b, F_ELEMENTS)?.len(&mut *caller)?;
    let order_len = field_i32(caller, &b, F_ORDER_LEN)?;
    if let Some(capacity) = rehash_capacity(cap0, size, order_len)? {
        if find_slot_hashed(caller, &b, value, key_hash)
            .await?
            .is_some()
        {
            return Ok(*recv);
        }
        rehash(caller, &b, capacity)?;
    }

    let elements = field_array(caller, &b, F_ELEMENTS)?;
    let order = field_array(caller, &b, F_ORDER)?;
    let order_len = field_i32(caller, &b, F_ORDER_LEN)?;
    let cap = probe_capacity(elements.len(&mut *caller)?)?;

    let hashes = field_array(caller, &b, F_HASHES)?;
    let positions = field_array(caller, &b, F_ORDER_POSITIONS)?;
    let mut i = key_hash & (cap - 1);
    let mut first_tomb: i32 = -1;
    for _ in 0..cap {
        fuel::charge(&mut *caller, fuel::ELEM, 1)?;
        let slot = elements.get(&mut *caller, i as u32)?;
        if is_null(&slot) {
            let ins = if first_tomb == -1 { i } else { first_tomb };
            elements.set(&mut *caller, ins as u32, *value)?;
            order.set(&mut *caller, order_len as u32, Val::I32(ins))?;
            hashes.set(&mut *caller, ins as u32, Val::I32(key_hash))?;
            positions.set(&mut *caller, ins as u32, Val::I32(order_len))?;
            b.set_field(&mut *caller, F_ORDER_LEN, Val::I32(order_len + 1))?;
            b.set_field(&mut *caller, F_SIZE, Val::I32(size + 1))?;
            return Ok(*recv);
        }
        if is_tombstone(caller, &slot)? {
            if first_tomb == -1 {
                first_tomb = i;
            }
        } else if index_value(caller, &hashes, i as u32)? == key_hash
            && equals(caller, value, &slot).await?
        {
            return Ok(*recv);
        }
        i = (i + 1) & (cap - 1);
    }
    Err(wasmtime::Error::msg("Set insertion found no empty bucket"))
}

/// `Set#has(self, value) -> boolean`.
pub(super) async fn has(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    value: &Val,
) -> wasmtime::Result<bool> {
    let encoded_key = encode_key(caller, value)?;
    let b = backing(caller, recv)?;
    Ok(find_slot(caller, &b, &encoded_key).await?.is_some())
}

/// Search at most one full probe cycle, including tables with no empty bucket.
async fn find_slot(
    caller: &mut Caller<'_, StoreData>,
    b: &Rooted<StructRef>,
    key: &Val,
) -> wasmtime::Result<Option<u32>> {
    let key_hash = hash(caller, key).await?;
    find_slot_hashed(caller, b, key, key_hash).await
}

async fn find_slot_hashed(
    caller: &mut Caller<'_, StoreData>,
    b: &Rooted<StructRef>,
    key: &Val,
    key_hash: i32,
) -> wasmtime::Result<Option<u32>> {
    let elements = field_array(caller, b, F_ELEMENTS)?;
    let cap = probe_capacity(elements.len(&mut *caller)?)?;
    let hashes = field_array(caller, b, F_HASHES)?;
    let mut i = key_hash & (cap - 1);
    for _ in 0..cap {
        fuel::charge(&mut *caller, fuel::ELEM, 1)?;
        let slot = elements.get(&mut *caller, i as u32)?;
        if is_null(&slot) {
            return Ok(None);
        }
        if !is_tombstone(caller, &slot)?
            && index_value(caller, &hashes, i as u32)? == key_hash
            && equals(caller, key, &slot).await?
        {
            return Ok(Some(i as u32));
        }
        i = (i + 1) & (cap - 1);
    }
    Ok(None)
}

/// `Set#delete(self, value) -> boolean`. Tombstones the slot and marks its
/// ledger entry `-1`.
pub(super) async fn delete(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    value: &Val,
) -> wasmtime::Result<bool> {
    let encoded_key = encode_key(caller, value)?;
    let value = &encoded_key;
    let b = backing(caller, recv)?;
    let elements = field_array(caller, &b, F_ELEMENTS)?;
    let order = field_array(caller, &b, F_ORDER)?;
    let positions = field_array(caller, &b, F_ORDER_POSITIONS)?;
    let Some(index) = find_slot(caller, &b, value).await? else {
        return Ok(false);
    };
    let position = index_value(caller, &positions, index)?;
    let position = u32::try_from(position).map_err(crate::runtime::host::fatal_host_error)?;
    let size = field_i32(caller, &b, F_SIZE)?;
    let remaining = size.checked_sub(1).filter(|n| *n >= 0).ok_or_else(|| {
        crate::runtime::host::fatal_host_error("Invalid collection size on deletion")
    })?;
    let tomb = host_map_tombstone(caller)?;
    elements.set(&mut *caller, index, tomb)?;
    order.set(&mut *caller, position, Val::I32(-1))?;
    b.set_field(&mut *caller, F_SIZE, Val::I32(remaining))?;
    Ok(true)
}

/// `Set#clear(self) -> void`. Swaps in fresh empty backing arrays.
pub(super) fn clear(caller: &mut Caller<'_, StoreData>, recv: &Val) -> wasmtime::Result<()> {
    let b = backing(caller, recv)?;
    let old_elements = field_array(caller, &b, F_ELEMENTS)?;
    let old_order = field_array(caller, &b, F_ORDER)?;
    let old_order_len = field_i32(caller, &b, F_ORDER_LEN)?;
    let elements = new_raw_array(caller, INITIAL_CAPACITY)?;
    let order = new_index_array(caller, INITIAL_CAPACITY)?;
    let hashes = new_index_array(caller, INITIAL_CAPACITY)?;
    let positions = new_index_array(caller, INITIAL_CAPACITY)?;
    b.set_field(
        &mut *caller,
        F_ELEMENTS,
        Val::AnyRef(Some(elements.to_anyref())),
    )?;
    b.set_field(&mut *caller, F_SIZE, Val::I32(0))?;
    b.set_field(&mut *caller, F_ORDER, Val::AnyRef(Some(order.to_anyref())))?;
    b.set_field(&mut *caller, F_ORDER_LEN, Val::I32(0))?;
    b.set_field(
        &mut *caller,
        F_HASHES,
        Val::AnyRef(Some(hashes.to_anyref())),
    )?;
    b.set_field(
        &mut *caller,
        F_ORDER_POSITIONS,
        Val::AnyRef(Some(positions.to_anyref())),
    )?;
    forward_cleared(
        caller,
        &old_elements,
        &old_order,
        old_order_len,
        &elements,
        &order,
    )
}

/// `Set#get size`: the element count, boxed as a getter slot returns it.
pub(super) fn size(caller: &mut Caller<'_, StoreData>, recv: &Val) -> wasmtime::Result<Val> {
    let b = backing(caller, recv)?;
    let n = field_i32(caller, &b, F_SIZE)?;
    Ok(Val::AnyRef(Some(
        crate::runtime::host::write_boxed_number_struct(caller, f64::from(n))?.to_anyref(),
    )))
}

/// Rehash live elements into a fresh array at the requested capacity, rebuilding
/// the insertion-order ledger from the old one (skipping `-1` tombstones).
fn rehash(
    caller: &mut Caller<'_, StoreData>,
    b: &Rooted<StructRef>,
    new_cap: i32,
) -> wasmtime::Result<()> {
    let old_elements = field_array(caller, b, F_ELEMENTS)?;
    let old_order = field_array(caller, b, F_ORDER)?;
    let old_hashes = field_array(caller, b, F_HASHES)?;
    let old_order_len = field_i32(caller, b, F_ORDER_LEN)?;
    // A fresh elements array, then one reinsertion per ledger entry.
    fuel::charge(
        &mut *caller,
        fuel::ELEM,
        (new_cap as u64)
            .saturating_mul(4)
            .saturating_add(old_order_len as u64),
    )?;

    let new_elements = new_raw_array(caller, new_cap)?;
    let new_order = new_index_array(caller, new_cap)?;
    let new_hashes = new_index_array(caller, new_cap)?;
    let new_positions = new_index_array(caller, new_cap)?;
    let mut new_order_len: i32 = 0;

    for o in 0..old_order_len {
        let Val::I32(probe_idx) = old_order.get(&mut *caller, o as u32)? else {
            return Err(wasmtime::Error::msg("Invalid collection ledger entry"));
        };
        if probe_idx == -1 {
            continue;
        }
        let elem = old_elements.get(&mut *caller, probe_idx as u32)?;
        let key_hash = index_value(caller, &old_hashes, probe_idx as u32)?;
        let mut k = key_hash & (new_cap - 1);
        let mut inserted = false;
        for _ in 0..new_cap {
            fuel::charge(&mut *caller, fuel::ELEM, 1)?;
            if is_null(&new_elements.get(&mut *caller, k as u32)?) {
                new_elements.set(&mut *caller, k as u32, elem)?;
                new_order.set(&mut *caller, new_order_len as u32, Val::I32(k))?;
                new_hashes.set(&mut *caller, k as u32, Val::I32(key_hash))?;
                new_positions.set(&mut *caller, k as u32, Val::I32(new_order_len))?;
                new_order_len += 1;
                inserted = true;
                break;
            }
            k = (k + 1) & (new_cap - 1);
        }
        if !inserted {
            return Err(wasmtime::Error::msg("Set rehash found no empty bucket"));
        }
    }

    b.set_field(
        &mut *caller,
        F_ELEMENTS,
        Val::AnyRef(Some(new_elements.to_anyref())),
    )?;
    b.set_field(
        &mut *caller,
        F_ORDER,
        Val::AnyRef(Some(new_order.to_anyref())),
    )?;
    b.set_field(&mut *caller, F_ORDER_LEN, Val::I32(new_order_len))?;
    b.set_field(
        &mut *caller,
        F_HASHES,
        Val::AnyRef(Some(new_hashes.to_anyref())),
    )?;
    b.set_field(
        &mut *caller,
        F_ORDER_POSITIONS,
        Val::AnyRef(Some(new_positions.to_anyref())),
    )?;
    forward_rehashed(caller, &old_elements, &new_elements, &new_order)
}

// ---------------------------------------------------------------------------
// forEach + iteration
// ---------------------------------------------------------------------------

/// Where the ledger walk finds a set's elements, ledger and ledger length.
const LEDGER: LedgerFields = LedgerFields {
    entries: F_ELEMENTS,
    order: F_ORDER,
    order_len: F_ORDER_LEN,
};

/// `Set#forEach(self, callback)` — calls `callback(element, element, set)` for
/// each element in insertion order. Like an iterator it walks the set live, so
/// it visits elements the callback adds and skips ones it deletes.
pub(super) async fn for_each(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    f: &Closure,
) -> wasmtime::Result<()> {
    let b = backing(caller, recv)?;
    // Kept in a host-allocated struct: a callback that grows or clears the set
    // leaves the cursor's arrays reachable from nothing else.
    let stored = LedgerCursor::start(caller, b, LEDGER)?.to_val(caller)?;
    loop {
        let mut cursor = LedgerCursor::from_val(caller, &stored)?;
        let Some(bucket) = cursor.next_bucket(caller, LEDGER)? else {
            return Ok(());
        };
        cursor.store(caller, &stored)?;
        let elem = set_element(caller, &cursor, bucket)?;
        // JS passes the element twice, keeping Map's `(value, key, map)` shape.
        f.call_dynamic(caller, &[elem, elem, *recv]).await?;
    }
}

/// The element in `bucket` of the set's current array.
fn set_element(
    caller: &mut Caller<'_, StoreData>,
    cursor: &LedgerCursor,
    bucket: u32,
) -> wasmtime::Result<Val> {
    let elements = cursor.current_array(caller, F_ELEMENTS)?;
    let elem = elements.get(&mut *caller, bucket)?;
    decode_key(caller, elem)
}

/// Build a `keys`/`values`/`entries`/`iterator` iterator over the set's
/// ledger. It walks the set live, as a JavaScript `Set` iterator does: see
/// [`LedgerCursor`].
fn make_set_iterator(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    kind: IterKind,
) -> wasmtime::Result<Val> {
    let b = backing(caller, recv)?;
    let cursor = LedgerCursor::start(caller, b, LEDGER)?.to_val(caller)?;

    let intr = intrinsic_types(&mut *caller)?;
    let (next_ty, next_struct) = next_closure_type(caller.engine(), &intr)?;
    let next = shared_next(
        caller,
        IteratorSource::Set,
        kind,
        next_ty,
        move |caller, params, results| set_next_step(caller, params, results, kind),
    )?;
    build_iterator(caller, IteratorTag::Set, next_struct, next, cursor)
}

/// One `next()` step: yield the element at the cursor's next live ledger slot,
/// or `{ done: true }`. `Keys`/`Values` both yield the element; `Entries` boxes
/// it into a `[value, value]` pair (mirroring `Map#entries`).
fn set_next_step(
    caller: &mut Caller<'_, StoreData>,
    params: &[Val],
    results: &mut [Val],
    kind: IterKind,
) -> wasmtime::Result<()> {
    let stored = abi_arg(params, 0)?;
    let mut cursor = LedgerCursor::from_val(caller, stored)?;
    let bucket = cursor.next_bucket(caller, LEDGER)?;
    cursor.store(caller, stored)?;
    let Some(bucket) = bucket else {
        *abi_result(results, 0)? = iter_done(caller)?;
        return Ok(());
    };
    let elem = set_element(caller, &cursor, bucket)?;
    let yielded = match kind {
        IterKind::Keys | IterKind::Values => elem,
        IterKind::Entries => {
            let pair = write_submilli_array_struct(caller, &[elem, elem])?;
            Val::AnyRef(Some(pair.to_anyref()))
        }
    };
    *abi_result(results, 0)? = iter_yield(caller, yielded)?;
    Ok(())
}

/// `keys`/`values`/`iterator` — sets have no separate keys, so all three yield
/// the elements in insertion order.
pub(super) fn values(caller: &mut Caller<'_, StoreData>, recv: &Val) -> wasmtime::Result<Val> {
    make_set_iterator(caller, recv, IterKind::Values)
}

/// `entries` — a `[value, value]`-pair cursor (the element repeats).
pub(super) fn entries(caller: &mut Caller<'_, StoreData>, recv: &Val) -> wasmtime::Result<Val> {
    make_set_iterator(caller, recv, IterKind::Entries)
}

// ---------------------------------------------------------------------------
// Algebra + relations (ES2025), composed over add/has + a ledger walk
// ---------------------------------------------------------------------------

/// Per-element filter for one [`add_pass`]: keep everything, or keep `elem` iff
/// `member.has(elem)` equals `want`.
enum Keep {
    All,
    IfMember { member: Val, want: bool },
}

/// "for elem in source (insertion order): if `keep`, result.add(elem)". `source`
/// is walked through its ledger; `result` is mutated through [`add`].
async fn add_pass(
    caller: &mut Caller<'_, StoreData>,
    source: &Val,
    keep: Keep,
    result: &Val,
) -> wasmtime::Result<()> {
    let b = backing(caller, source)?;
    let elements = field_array(caller, &b, F_ELEMENTS)?;
    let order = field_array(caller, &b, F_ORDER)?;
    let order_len = field_i32(caller, &b, F_ORDER_LEN)?;
    for o in 0..order_len {
        let Val::I32(idx) = order.get(&mut *caller, o as u32)? else {
            continue;
        };
        if idx == -1 {
            continue;
        }
        let elem = elements.get(&mut *caller, idx as u32)?;
        let elem = decode_key(caller, elem)?;
        let keep_it = match &keep {
            Keep::All => true,
            Keep::IfMember { member, want } => has(caller, member, &elem).await? == *want,
        };
        if keep_it {
            add(caller, result, &elem).await?;
        }
    }
    Ok(())
}

/// `Set#union(self, other) -> Set` — every element of `self` then of `other`
/// (`add` dedups); first-seen insertion order kept.
pub(super) async fn union(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    other: &Val,
) -> wasmtime::Result<Val> {
    let result = build_empty(caller)?;
    add_pass(caller, recv, Keep::All, &result).await?;
    add_pass(caller, other, Keep::All, &result).await?;
    Ok(result)
}

/// `Set#intersection(self, other) -> Set` — elements of `self` also in `other`.
pub(super) async fn intersection(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    other: &Val,
) -> wasmtime::Result<Val> {
    let result = build_empty(caller)?;
    add_pass(
        caller,
        recv,
        Keep::IfMember {
            member: *other,
            want: true,
        },
        &result,
    )
    .await?;
    Ok(result)
}

/// `Set#difference(self, other) -> Set` — elements of `self` not in `other`.
pub(super) async fn difference(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    other: &Val,
) -> wasmtime::Result<Val> {
    let result = build_empty(caller)?;
    add_pass(
        caller,
        recv,
        Keep::IfMember {
            member: *other,
            want: false,
        },
        &result,
    )
    .await?;
    Ok(result)
}

/// `Set#symmetricDifference(self, other) -> Set` — elements in exactly one of
/// the two: `self`'s not in `other`, then `other`'s not in `self`.
pub(super) async fn symmetric_difference(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    other: &Val,
) -> wasmtime::Result<Val> {
    let result = build_empty(caller)?;
    add_pass(
        caller,
        recv,
        Keep::IfMember {
            member: *other,
            want: false,
        },
        &result,
    )
    .await?;
    add_pass(
        caller,
        other,
        Keep::IfMember {
            member: *recv,
            want: false,
        },
        &result,
    )
    .await?;
    Ok(result)
}

/// "for elem in source: if `member.has(elem) == fail_when_found`, return false".
/// `false`/`false` → subset/superset (fail on a miss); `_`/`true` → disjoint
/// (fail on a hit).
async fn relation(
    caller: &mut Caller<'_, StoreData>,
    source: &Val,
    member: &Val,
    fail_when_found: bool,
) -> wasmtime::Result<bool> {
    let b = backing(caller, source)?;
    let elements = field_array(caller, &b, F_ELEMENTS)?;
    let order = field_array(caller, &b, F_ORDER)?;
    let order_len = field_i32(caller, &b, F_ORDER_LEN)?;
    for o in 0..order_len {
        let Val::I32(idx) = order.get(&mut *caller, o as u32)? else {
            continue;
        };
        if idx == -1 {
            continue;
        }
        let elem = elements.get(&mut *caller, idx as u32)?;
        let elem = decode_key(caller, elem)?;
        if has(caller, member, &elem).await? == fail_when_found {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `Set#isSubsetOf(self, other)` — every element of `self` is in `other`.
pub(super) async fn is_subset_of(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    other: &Val,
) -> wasmtime::Result<bool> {
    relation(caller, recv, other, false).await
}

/// `Set#isSupersetOf(self, other)` — every element of `other` is in `self`.
pub(super) async fn is_superset_of(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    other: &Val,
) -> wasmtime::Result<bool> {
    relation(caller, other, recv, false).await
}

/// `Set#isDisjointFrom(self, other)` — `self` and `other` share no element.
pub(super) async fn is_disjoint_from(
    caller: &mut Caller<'_, StoreData>,
    recv: &Val,
    other: &Val,
) -> wasmtime::Result<bool> {
    relation(caller, recv, other, true).await
}

// ---------------------------------------------------------------------------
// Constructor (`new Set(init)`)
// ---------------------------------------------------------------------------

/// `new Set(init?)`: a fresh instance, filled from the initializer.
pub(super) async fn construct(
    caller: &mut Caller<'_, StoreData>,
    init: &Val,
) -> wasmtime::Result<Val> {
    let coll = build_empty(caller)?;
    fill(caller, &coll, init, false).await?;
    Ok(coll)
}

/// `super(init?)` of a subclass: attach fresh state to the instance its
/// constructor made, then fill it. As in JavaScript, the values go through
/// the instance's own `add`, which the subclass may override.
pub(super) async fn construct_into(
    caller: &mut Caller<'_, StoreData>,
    this: &Val,
    init: &Val,
) -> wasmtime::Result<()> {
    let state = new_state(caller)?;
    let instance = crate::runtime::prelude::iterator::as_struct(caller, this, "Set receiver")?;
    crate::runtime::host_class::set_payload_slot(caller, &instance, STATE_SLOT, state)?;
    let through_add = !is_exact_set(caller, this)?;
    fill(caller, this, init, through_add).await
}

/// Add the initializer's values: `null` or `undefined` → none; an `$Array` →
/// each element; a `$string` → each code point (surrogate-pair-aware); a `Set`
/// built by the class → its `values()` cursor; any other value → drive the
/// iterator protocol (an `iterator()` method if present, else the value
/// itself), reading each `{ done, value }` result. Values are deduplicated by
/// `add`. `through_add` adds through the receiver's `add` vtable slot rather
/// than the host's own.
async fn fill(
    caller: &mut Caller<'_, StoreData>,
    coll: &Val,
    init: &Val,
    through_add: bool,
) -> wasmtime::Result<()> {
    if super::undefined::is_nullish(caller, init)? {
        return Ok(());
    }

    let intr = intrinsic_types(&mut *caller)?;
    if is_a(caller, init, &intr.array)? {
        for elem in read_array_vals(caller, init)? {
            add_value(caller, coll, elem, through_add).await?;
        }
        return Ok(());
    }
    if is_a(caller, init, &intr.string)? {
        for cp in super::collection::string_code_points(caller, init)? {
            add_value(caller, coll, cp, through_add).await?;
        }
        return Ok(());
    }

    // The iterator, each object its `next()` returns, and a value a getter
    // yields come from guest calls.
    let kept_iterator = KeptValue::new(caller)?;
    let kept_result = KeptValue::new(caller)?;
    let kept_value = KeptValue::new(caller)?;
    let it = if is_exact_set(caller, init)? {
        values(caller, init)?
    } else if let Some(iter_method) = object_field(caller, init, "iterator")? {
        let c = closure::read(caller, &iter_method, "Set ctor iterable")?;
        c.call(caller, &[]).await?
    } else {
        *init
    };
    kept_iterator.set(caller, it)?;

    let next = object_field(caller, &it, "next")?
        .ok_or_else(|| wasmtime::Error::msg("Set ctor: initializer is not iterable"))?;
    let next_closure = closure::read(caller, &next, "Set ctor iterator")?;
    loop {
        let result = next_closure.call(caller, &[]).await?;
        kept_result.set(caller, result)?;
        let Some(value) = iterator_result_value(caller, &result, &kept_value).await? else {
            break;
        };
        add_value(caller, coll, value, through_add).await?;
    }
    Ok(())
}

async fn add_value(
    caller: &mut Caller<'_, StoreData>,
    coll: &Val,
    value: Val,
    through_add: bool,
) -> wasmtime::Result<()> {
    if through_add {
        dispatch_vtable_slot(caller, coll, install::ADD_VTABLE_FIELD, &[value]).await?;
    } else {
        add(caller, coll, &value).await?;
    }
    Ok(())
}

/// A fresh empty `Set` instance.
fn build_empty(caller: &mut Caller<'_, StoreData>) -> wasmtime::Result<Val> {
    let state = new_state(caller)?;
    let instance = class(caller)?.new_instance(caller, &[state])?;
    Ok(Val::AnyRef(Some(instance.to_anyref())))
}

/// A fresh empty `$SetBacking` carrying the host object vtable.
fn new_state(caller: &mut Caller<'_, StoreData>) -> wasmtime::Result<Val> {
    let intr = intrinsic_types(&mut *caller)?;
    let ty = set_backing_struct(caller.engine(), &intr)?;
    let vtable = host_object_vtable(caller)?;
    let elements = new_raw_array(caller, INITIAL_CAPACITY)?;
    let order = new_index_array(caller, INITIAL_CAPACITY)?;
    let hashes = new_index_array(caller, INITIAL_CAPACITY)?;
    let positions = new_index_array(caller, INITIAL_CAPACITY)?;
    let pre = StructRefPre::new(&mut *caller, ty);
    let st = StructRef::new(
        &mut *caller,
        &pre,
        &[
            vtable,
            Val::AnyRef(Some(elements.to_anyref())),
            Val::I32(0),
            Val::AnyRef(Some(order.to_anyref())),
            Val::I32(0),
            Val::AnyRef(Some(hashes.to_anyref())),
            Val::AnyRef(Some(positions.to_anyref())),
        ],
    )?;
    Ok(Val::AnyRef(Some(st.to_anyref())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::intrinsics::declare_intrinsic_types;
    use crate::runtime::intrinsic_types::build_intrinsic_types;
    use wasm_encoder::{
        ConstExpr, ExportKind, ExportSection, GlobalSection, GlobalType as EncGlobalType,
        HeapType as EncHeapType, Module, RefType as EncRefType, TypeSection, ValType as EncValType,
    };
    use wasmtime::{Config, Engine};

    /// The host `$SetBacking` must canonically equal the `$Object` subtype
    /// codegen emits (`declare_intrinsic_types`); otherwise a host-built set's
    /// `ref.cast` to `$SetBacking` would trap at the receiver of every method.
    #[test]
    fn set_backing_matches_codegen() {
        let mut config = Config::new();
        config.wasm_gc(true);
        config.wasm_function_references(true);
        let engine = Engine::new(&config).unwrap();

        let intr = build_intrinsic_types(&engine).unwrap();
        let host = set_backing_struct(&engine, &intr).unwrap();

        let mut module = Module::new();
        let mut types = TypeSection::new();
        let idx = declare_intrinsic_types(&mut types);
        let backing_idx = idx.set;
        module.section(&types);

        let mut globals = GlobalSection::new();
        globals.global(
            EncGlobalType {
                val_type: EncValType::Ref(EncRefType {
                    nullable: true,
                    heap_type: EncHeapType::Concrete(backing_idx),
                }),
                mutable: false,
                shared: false,
            },
            &ConstExpr::ref_null(EncHeapType::Concrete(backing_idx)),
        );
        let mut exports = ExportSection::new();
        exports.export("backing", ExportKind::Global, 0);
        module.section(&globals);
        module.section(&exports);

        let module = wasmtime::Module::new(&engine, module.finish()).unwrap();
        let recovered = module
            .get_export("backing")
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
        assert!(StructType::eq(&host, &recovered));
    }
}
