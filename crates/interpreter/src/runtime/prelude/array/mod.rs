//! The submilli array's operations — the Rust port of the prelude's `Array`
//! and `ArrayConstructor` methods.
//!
//! Unlike the string port, these work in wasmtime's value space: an array holds
//! boxed object references, higher-order methods call back into a *guest*
//! closure once per element, and the searching/`join`/default-`sort` paths
//! re-enter each element's vtable (`toString`/`equals`). The `$Array`
//! marshalling and host-fn registration live in [`install`]; the shared
//! [`Closure`](crate::runtime::prelude::closure::Closure) handles callbacks.
//! This file is the iteration and the element math.
//!
//! Mutators retain the receiver's identity and spare backing capacity. Methods
//! that call guest code snapshot and root their inputs before callbacks run.

mod install;
pub(super) mod sort;

pub(crate) use install::{array_like_of, array_like_type, declare_types};
pub use install::{declare, install};
pub(crate) use sort::merge_sort;

use wasmtime::{Caller, StructRef, StructRefPre, Val};

use crate::runtime::StoreData;
use crate::runtime::array_storage::ArrayStorage;
use crate::runtime::host::{host_boxed_number_vtable, write_submilli_array_struct};
use crate::runtime::intrinsic_types::intrinsic_types;
use crate::runtime::prelude::closure::Closure;
use crate::runtime::prelude::collection::both_nan;
use crate::runtime::prelude::iterator::{IterKind, IteratorSource, make_index_iterator};
use crate::runtime::prelude::keep::{KeptValue, KeptValues, keep_all};
use crate::runtime::prelude::vtable::{dispatch_vtable_slot, read_string_units};

// ---------------------------------------------------------------------------
// Marshalling helpers
// ---------------------------------------------------------------------------

/// Read an `$Array` `Val` into its boxed elements, snapshotting up front so a
/// callback may mutate the source array during iteration.
pub(super) fn read_array(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    _name: &str,
) -> wasmtime::Result<Vec<Val>> {
    crate::runtime::array_storage::ArrayStorage::read(caller, val)?.snapshot(caller)
}

/// [`read_array`] for a method that runs the program's code while it holds
/// the elements: a callback, or an element's own `toString`. That code can
/// drop them from the source array, leaving the snapshot the only thing that
/// refers to them, so it is kept reachable. Element `equals` and `hash` are
/// never the program's, so the searching methods read without keeping.
pub(super) fn read_kept_array(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    name: &str,
) -> wasmtime::Result<Vec<Val>> {
    let elements = read_array(caller, val, name)?;
    keep_all(caller, &elements)?;
    Ok(elements)
}

/// Build a fresh `$Array` `Val` from already-boxed elements.
fn build_array(caller: &mut Caller<'_, StoreData>, elements: &[Val]) -> wasmtime::Result<Val> {
    let st = write_submilli_array_struct(caller, elements)?;
    Ok(Val::AnyRef(Some(st.to_anyref())))
}

/// Replace the live elements, retaining capacity and clearing removed slots.
fn replace_elements(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    elements: &[Val],
) -> wasmtime::Result<()> {
    crate::runtime::array_storage::ArrayStorage::read(caller, receiver)?.replace(caller, elements)
}

/// Box an `f64` into a `$boxed_number` object (for iterator indices).
fn box_number(caller: &mut Caller<'_, StoreData>, n: f64) -> wasmtime::Result<Val> {
    let boxed = intrinsic_types(&mut *caller)?.boxed_number.clone();
    let vtable = host_boxed_number_vtable(caller)?;
    let pre = StructRefPre::new(&mut *caller, boxed);
    let st = StructRef::new(&mut *caller, &pre, &[vtable, Val::F64(n.to_bits())])?;
    Ok(Val::AnyRef(Some(st.to_anyref())))
}

/// A tagged template's template object's `raw` array, or `None` for any other
/// value (its `raw` array included). `raw` is a non-enumerable, read-only,
/// non-configurable own property: reads, `in` and `Object.hasOwn` see it, and
/// `Object.keys`, a spread, `for…in` and `JSON.stringify` do not.
pub(crate) fn template_raw(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<Option<Val>> {
    use crate::runtime::host::fatal_host_error;
    let Val::AnyRef(Some(any)) = val else {
        return Ok(None);
    };
    let Some(st) = any.as_struct(&mut *caller).map_err(fatal_host_error)? else {
        return Ok(None);
    };
    let intr = intrinsic_types(&mut *caller)?;
    if !st
        .matches_ty(&*caller, &intr.frozen_array)
        .map_err(fatal_host_error)?
    {
        return Ok(None);
    }
    let raw = st.field(&mut *caller, 3).map_err(fatal_host_error)?;
    Ok((!matches!(raw, Val::AnyRef(None))).then_some(raw))
}

/// Whether `key` names a template object's own `raw` on `val`.
pub(crate) fn has_template_raw(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    key: &[u16],
) -> wasmtime::Result<bool> {
    Ok("raw".encode_utf16().eq(key.iter().copied()) && template_raw(caller, val)?.is_some())
}

/// Whether `val` is a (non-null) `$Array` — backs `flat`/`flatMap` flattening.
pub(super) fn is_array(caller: &mut Caller<'_, StoreData>, val: &Val) -> wasmtime::Result<bool> {
    let Val::AnyRef(Some(any)) = val else {
        return Ok(false);
    };
    let Some(st) = any.as_struct(&mut *caller)? else {
        return Ok(false);
    };
    let array_ty = intrinsic_types(&mut *caller)?.array.clone();
    st.matches_ty(&*caller, &array_ty)
}

fn is_null(v: &Val) -> bool {
    matches!(v, Val::AnyRef(None))
}

/// The element's `toString()` (vtable slot 0) as code units — `join` and the
/// default `sort` order. `null` has no vtable, so each caller decides its text:
/// JavaScript joins it as `""` but sorts it as `"null"`.
async fn element_to_string(
    caller: &mut Caller<'_, StoreData>,
    elem: Val,
) -> wasmtime::Result<Vec<u16>> {
    if is_null(&elem) {
        return Err(wasmtime::Error::msg("array element toString: null element"));
    }
    let s = dispatch_vtable_slot(caller, &elem, 0, &[]).await?;
    read_string_units(caller, &s, "array element toString result")
}

/// An element's text in `join`: `null` joins as the empty string, as in JavaScript
/// (`[1, null].join()` is `"1,"`).
async fn join_text(caller: &mut Caller<'_, StoreData>, elem: Val) -> wasmtime::Result<Vec<u16>> {
    if super::undefined::is_nullish(caller, &elem)? {
        return Ok(Vec::new());
    }
    element_to_string(caller, elem).await
}

/// Whether `slot` holds `target` — `indexOf`/`lastIndexOf`/`includes`. `null`
/// equals only `null` (`[1, null].indexOf(null)` is `1`) and is decided here: a null
/// slot has no vtable, and a class's `equals` cannot take a null argument.
async fn element_matches(
    caller: &mut Caller<'_, StoreData>,
    slot: Val,
    target: Val,
) -> wasmtime::Result<bool> {
    if is_null(&slot) || is_null(&target) {
        return Ok(is_null(&slot) && is_null(&target));
    }
    let left_undefined = super::undefined::is_undefined(caller, &slot)?;
    let right_undefined = super::undefined::is_undefined(caller, &target)?;
    if left_undefined || right_undefined {
        return Ok(left_undefined && right_undefined);
    }
    element_equals(caller, slot, target).await
}

/// Whether `slot` equals `target` via `slot`'s `equals` (vtable slot 2).
async fn element_equals(
    caller: &mut Caller<'_, StoreData>,
    slot: Val,
    target: Val,
) -> wasmtime::Result<bool> {
    match dispatch_vtable_slot(caller, &slot, 2, &[target]).await? {
        Val::I32(b) => Ok(b != 0),
        other => Err(wasmtime::Error::msg(format!(
            "array element equals returned {other:?}, expected i32"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Index math (ported 1:1 from the Wasm bodies)
// ---------------------------------------------------------------------------

/// `i32.trunc_sat_f64_s` — Rust's `as i32` saturates (NaN → 0) identically.
fn trunc_sat(x: f64) -> i32 {
    x as i32
}

/// JS slice/fill/copyWithin index: `if x<0 {x+=len}; clamp to [0, len]`.
fn norm_clamp(x: f64, len: i32) -> i32 {
    let mut i = trunc_sat(x);
    if i < 0 {
        i += len;
    }
    i.clamp(0, len)
}

/// `at` index: from-end on negatives, `None` when out of `[0, len)`.
fn at_index(x: f64, len: i32) -> Option<usize> {
    let mut i = trunc_sat(x);
    if i < 0 {
        i += len;
    }
    if i < 0 || i >= len {
        None
    } else {
        Some(i as usize)
    }
}

/// Forward search start (`indexOf`/`includes`): from-end on negatives, floored at 0.
fn fwd_from(x: f64, len: i32) -> i32 {
    let mut fi = trunc_sat(x);
    if fi < 0 {
        fi += len;
    }
    fi.max(0)
}

/// Backward search start (`lastIndexOf`): from-end on negatives, `None` below 0,
/// capped at `len-1`.
fn last_from(x: f64, len: i32) -> Option<i32> {
    let mut fi = trunc_sat(x);
    if fi < 0 {
        fi += len;
    }
    if fi < 0 {
        return None;
    }
    Some(fi.min(len - 1))
}

// ---------------------------------------------------------------------------
// Accessors
// ---------------------------------------------------------------------------

/// `at(index)`: one element read in place, `undefined` out of range.
fn at(caller: &mut Caller<'_, StoreData>, receiver: &Val, index: f64) -> wasmtime::Result<Val> {
    let storage = ArrayStorage::read(caller, receiver)?;
    match at_index(index, storage.len as i32) {
        Some(i) => storage.get(caller, i as u32),
        None => super::undefined::value(caller),
    }
}

/// `slice(start, end)`: only the kept range is read.
fn slice(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    start: f64,
    end: f64,
) -> wasmtime::Result<Vec<Val>> {
    let storage = ArrayStorage::read(caller, receiver)?;
    let len = storage.len as i32;
    let si = norm_clamp(start, len);
    let count = (norm_clamp(end, len) - si).max(0);
    storage.range(caller, si as u32, count as u32)
}

/// `concat(...others: T[][])`: this array's elements followed by every element
/// of each `others` array.
fn concat(
    caller: &mut Caller<'_, StoreData>,
    mut acc: Vec<Val>,
    others: &Val,
) -> wasmtime::Result<Vec<Val>> {
    // As in JS, an array argument contributes its elements and anything else
    // is appended as one element.
    for item in read_array(caller, others, "Array#concat")? {
        if is_array(caller, &item)? {
            acc.extend(read_array(caller, &item, "Array#concat")?);
        } else {
            acc.push(item);
        }
    }
    Ok(acc)
}

async fn index_of(
    caller: &mut Caller<'_, StoreData>,
    elements: Vec<Val>,
    target: Val,
    from: f64,
) -> wasmtime::Result<f64> {
    let len = elements.len() as i32;
    let mut i = fwd_from(from, len);
    while i < len {
        let e = elements[i as usize];
        if element_matches(caller, e, target).await? {
            return Ok(i as f64);
        }
        i += 1;
    }
    Ok(-1.0)
}

async fn last_index_of(
    caller: &mut Caller<'_, StoreData>,
    elements: Vec<Val>,
    target: Val,
    from: f64,
) -> wasmtime::Result<f64> {
    let len = elements.len() as i32;
    let Some(mut i) = last_from(from, len) else {
        return Ok(-1.0);
    };
    while i >= 0 {
        let e = elements[i as usize];
        if element_matches(caller, e, target).await? {
            return Ok(i as f64);
        }
        i -= 1;
    }
    Ok(-1.0)
}

async fn includes(
    caller: &mut Caller<'_, StoreData>,
    elements: Vec<Val>,
    target: Val,
    from: f64,
) -> wasmtime::Result<bool> {
    let len = elements.len() as i32;
    let mut i = fwd_from(from, len);
    while i < len {
        let e = elements[i as usize];
        // SameValueZero, unlike `indexOf`'s `===`: `NaN` finds `NaN`.
        if element_matches(caller, e, target).await? || both_nan(caller, &e, &target)? {
            return Ok(true);
        }
        i += 1;
    }
    Ok(false)
}

async fn join(
    caller: &mut Caller<'_, StoreData>,
    elements: Vec<Val>,
    sep: Vec<u16>,
) -> wasmtime::Result<Vec<u16>> {
    if elements.is_empty() {
        return Ok(Vec::new());
    }
    let mut acc = join_text(caller, elements[0]).await?;
    for &e in &elements[1..] {
        acc.extend_from_slice(&sep);
        let s = join_text(caller, e).await?;
        acc.extend_from_slice(&s);
    }
    Ok(acc)
}

// ---------------------------------------------------------------------------
// Mutators (snapshot transforms preserve receiver identity)
// ---------------------------------------------------------------------------

fn push(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    items: Vec<Val>,
) -> wasmtime::Result<f64> {
    let mut storage = ArrayStorage::read(caller, receiver)?;
    // With no items, JavaScript still writes `length`.
    storage.ensure_writable(caller)?;
    let mut length = f64::from(storage.len);
    for item in items {
        length = storage.push(caller, item)?;
    }
    Ok(length)
}

/// `xs.length = value`: truncates in place. JavaScript would also grow the
/// array with holes, which Submilli arrays cannot hold, so growth throws.
pub(crate) fn set_length(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    value: f64,
) -> wasmtime::Result<()> {
    // A frozen `length` is not writable, whatever the value.
    ArrayStorage::read(caller, receiver)?.ensure_writable(caller)?;
    let length = valid_length(value)?;
    let mut storage = ArrayStorage::read(caller, receiver)?;
    if length > storage.len {
        return Err(crate::runtime::host::range_error(format!(
            "Cannot grow an array by writing length {value}; its length is {}",
            storage.len
        )));
    }
    storage.resize(caller, length as usize, Val::null_any_ref())
}

/// `value` as an array length, which JavaScript requires to be an integer from
/// 0 to 2^32 - 1; any other number throws `RangeError`.
fn valid_length(value: f64) -> wasmtime::Result<u32> {
    if value >= 0.0 && value.fract() == 0.0 && value <= f64::from(u32::MAX) {
        Ok(value as u32)
    } else {
        Err(crate::runtime::host::range_error("Invalid array length"))
    }
}

/// `pop()`: the last element, removed in place; `undefined` when empty.
fn pop(caller: &mut Caller<'_, StoreData>, receiver: &Val) -> wasmtime::Result<Val> {
    let popped = ArrayStorage::read(caller, receiver)?.pop(caller)?;
    match popped {
        Some(value) => Ok(value),
        None => super::undefined::value(caller),
    }
}

fn shift(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    mut elements: Vec<Val>,
) -> wasmtime::Result<Val> {
    if elements.is_empty() {
        // JavaScript still writes `length`.
        ArrayStorage::read(caller, receiver)?.ensure_writable(caller)?;
        return super::undefined::value(caller);
    }
    let first = elements.remove(0);
    replace_elements(caller, receiver, &elements)?;
    Ok(first)
}

fn unshift(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    elements: Vec<Val>,
    mut items: Vec<Val>,
) -> wasmtime::Result<f64> {
    items.extend(elements);
    let n = items.len() as f64;
    replace_elements(caller, receiver, &items)?;
    Ok(n)
}

fn reverse(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    mut elements: Vec<Val>,
) -> wasmtime::Result<Val> {
    // Fewer than two elements swap nothing, so a frozen array does not throw.
    if elements.len() < 2 {
        return Ok(*receiver);
    }
    elements.reverse();
    replace_elements(caller, receiver, &elements)?;
    Ok(*receiver)
}

fn fill(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    mut elements: Vec<Val>,
    value: Val,
    start: f64,
    end: f64,
) -> wasmtime::Result<Val> {
    let len = elements.len() as i32;
    let si = norm_clamp(start, len);
    let ei = norm_clamp(end, len);
    // An empty range writes nothing, so a frozen array does not throw.
    if si >= ei {
        return Ok(*receiver);
    }
    for slot in elements.iter_mut().take(ei as usize).skip(si as usize) {
        *slot = value;
    }
    replace_elements(caller, receiver, &elements)?;
    Ok(*receiver)
}

fn copy_within(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    mut elements: Vec<Val>,
    target: f64,
    start: f64,
    end: f64,
) -> wasmtime::Result<Val> {
    let len = elements.len() as i32;
    let ti = norm_clamp(target, len);
    let si = norm_clamp(start, len);
    let ei = norm_clamp(end, len);
    let mut count = (ei - si).max(0);
    let rem = len - ti;
    if count > rem {
        count = rem;
    }
    // Copying nothing writes nothing, so a frozen array does not throw.
    if count <= 0 {
        return Ok(*receiver);
    }
    // Copy the source span first so overlapping ranges stay memmove-correct.
    let src: Vec<Val> = elements[si as usize..(si + count) as usize].to_vec();
    for (k, v) in src.into_iter().enumerate() {
        elements[ti as usize + k] = v;
    }
    replace_elements(caller, receiver, &elements)?;
    Ok(*receiver)
}

/// The removed span and the post-splice element list — shared by `splice` and
/// `toSpliced`.
fn splice_parts(
    elements: &[Val],
    start: f64,
    delete_count: f64,
    items: Vec<Val>,
) -> (Vec<Val>, Vec<Val>) {
    let len = elements.len() as i32;
    let si = norm_clamp(start, len);
    let mut dc = trunc_sat(delete_count).max(0);
    let rem = len - si;
    if dc > rem {
        dc = rem;
    }
    let (si, dc) = (si as usize, dc as usize);
    let removed = elements[si..si + dc].to_vec();
    let mut result = Vec::with_capacity(elements.len() - dc + items.len());
    result.extend_from_slice(&elements[..si]);
    result.extend(items);
    result.extend_from_slice(&elements[si + dc..]);
    (removed, result)
}

fn splice(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    elements: Vec<Val>,
    start: f64,
    delete_count: f64,
    items: Vec<Val>,
) -> wasmtime::Result<Val> {
    let (removed, result) = splice_parts(&elements, start, delete_count, items);
    // Built while the receiver still holds the removed elements: once they are
    // swapped out nothing else does, and an allocation may collect.
    let removed = build_array(caller, &removed)?;
    replace_elements(caller, receiver, &result)?;
    Ok(removed)
}

async fn sort(
    caller: &mut Caller<'_, StoreData>,
    receiver: &Val,
    mut elements: Vec<Val>,
    cmp: Option<Closure>,
) -> wasmtime::Result<Val> {
    // Fewer than two elements need no reordering. Node writes nothing back
    // then, so a frozen array does not throw (the specification would write
    // a single element back and throw).
    if elements.len() < 2 {
        return Ok(*receiver);
    }
    sort_elems(caller, &mut elements, cmp.as_ref()).await?;
    // Re-read the storage: the comparator may have pushed or popped.
    ArrayStorage::read(caller, receiver)?.overwrite_prefix(caller, &elements)?;
    Ok(*receiver)
}

// ---------------------------------------------------------------------------
// Immutable variants (build a fresh result; receiver untouched)
// ---------------------------------------------------------------------------

fn to_reversed(mut elements: Vec<Val>) -> Vec<Val> {
    elements.reverse();
    elements
}

async fn to_sorted(
    caller: &mut Caller<'_, StoreData>,
    mut elements: Vec<Val>,
    cmp: Option<Closure>,
) -> wasmtime::Result<Vec<Val>> {
    sort_elems(caller, &mut elements, cmp.as_ref()).await?;
    Ok(elements)
}

/// Stable sort by the program's comparator, or by element `toString()` for the
/// default order.
async fn sort_elems(
    caller: &mut Caller<'_, StoreData>,
    elements: &mut Vec<Val>,
    cmp: Option<&Closure>,
) -> wasmtime::Result<()> {
    let original_len = elements.len();
    let mut defined_len = 0usize;
    for index in 0..original_len {
        let element = *elements
            .get(index)
            .ok_or_else(|| crate::runtime::host::fatal_host_error("sort: invalid element index"))?;
        if !super::undefined::is_undefined(caller, &element)? {
            let slot = elements.get_mut(defined_len).ok_or_else(|| {
                crate::runtime::host::fatal_host_error("sort: invalid output index")
            })?;
            *slot = element;
            defined_len += 1;
        }
    }
    elements.truncate(defined_len);
    match cmp {
        Some(cmp) => merge_sort(caller, elements, cmp, |_, element| Ok(element)).await?,
        None => sort::sort_by_string(caller, elements).await?,
    }
    if defined_len != original_len {
        let undefined = super::undefined::value(caller)?;
        elements
            .try_reserve_exact(original_len - defined_len)
            .map_err(crate::runtime::host::fatal_host_error)?;
        elements.resize(original_len, undefined);
    }
    Ok(())
}

/// `None` when `index` is out of range — [`install`] raises the catchable
/// `Error("index out of range")`.
fn with(elements: &[Val], index: f64, value: Val) -> Option<Vec<Val>> {
    let i = at_index(index, elements.len() as i32)?;
    let mut new = elements.to_vec();
    new[i] = value;
    Some(new)
}

// ---------------------------------------------------------------------------
// Higher-order methods (re-enter a guest closure per element)
// ---------------------------------------------------------------------------

/// An element callback, called with `(value, index, array)` as TypeScript
/// types it — or `(value, index)` without an array, as `Array.from`'s `mapFn`.
/// Its slot is erased, so it may be any function: it is passed only the
/// arguments it reads, and the index is boxed only when it reads that.
pub(in crate::runtime::prelude) struct ElementCallback<'a> {
    f: &'a Closure,
    reads: usize,
    array: Option<Val>,
}

impl<'a> ElementCallback<'a> {
    pub(in crate::runtime::prelude) fn new(
        caller: &mut Caller<'_, StoreData>,
        f: &'a Closure,
        array: Option<Val>,
    ) -> wasmtime::Result<Self> {
        let reads = f.arguments_read(caller)?;
        Ok(Self { f, reads, array })
    }

    /// Call on the element at `index`, after `leading` (`reduce`'s accumulator).
    pub(in crate::runtime::prelude) async fn call(
        &self,
        caller: &mut Caller<'_, StoreData>,
        leading: Option<Val>,
        value: Val,
        index: usize,
    ) -> wasmtime::Result<Val> {
        let mut args: Vec<Val> = leading.into_iter().chain([value]).collect();
        if args.len() < self.reads {
            args.push(box_number(caller, index as f64)?);
        }
        if let Some(array) = self.array
            && args.len() < self.reads
        {
            args.push(array);
        }
        self.f.call_dynamic(caller, &args).await
    }

    pub(in crate::runtime::prelude) async fn test(
        &self,
        caller: &mut Caller<'_, StoreData>,
        value: Val,
        index: usize,
    ) -> wasmtime::Result<bool> {
        let mut scope = wasmtime::RootScope::new(caller);
        let mut caller = scope.caller();
        let result = self.call(&mut caller, None, value, index).await?;
        super::value::truthy(&mut caller, &result)
    }
}

/// `Array.prototype.forEach`: invoke `f` once per element, left to right.
pub async fn for_each(
    caller: &mut Caller<'_, StoreData>,
    array: Val,
    elements: Vec<Val>,
    f: &Closure,
) -> wasmtime::Result<()> {
    let f = ElementCallback::new(caller, f, Some(array))?;
    for (index, elem) in elements.into_iter().enumerate() {
        f.call(caller, None, elem, index).await?;
    }
    Ok(())
}

async fn map(
    caller: &mut Caller<'_, StoreData>,
    array: Val,
    elements: Vec<Val>,
    f: &Closure,
) -> wasmtime::Result<Vec<Val>> {
    let f = ElementCallback::new(caller, f, Some(array))?;
    let mut out = KeptValues::with_capacity(caller, elements.len())?;
    for (index, elem) in elements.into_iter().enumerate() {
        let mapped = f.call(caller, None, elem, index).await?;
        out.push(caller, mapped)?;
    }
    Ok(out.values().to_vec())
}

async fn filter(
    caller: &mut Caller<'_, StoreData>,
    array: Val,
    elements: Vec<Val>,
    pred: &Closure,
) -> wasmtime::Result<Vec<Val>> {
    let pred = ElementCallback::new(caller, pred, Some(array))?;
    let mut out = Vec::new();
    for (index, elem) in elements.into_iter().enumerate() {
        if pred.test(caller, elem, index).await? {
            out.push(elem);
        }
    }
    Ok(out)
}

/// `reduce`, or with `reverse` `reduceRight`: fold `(acc, value, index, array)`
/// over the elements.
async fn reduce(
    caller: &mut Caller<'_, StoreData>,
    array: Val,
    elements: Vec<Val>,
    f: &Closure,
    mut acc: Val,
    reverse: bool,
) -> wasmtime::Result<Val> {
    let f = ElementCallback::new(caller, f, Some(array))?;
    let mut indexed: Vec<(usize, Val)> = elements.into_iter().enumerate().collect();
    if reverse {
        indexed.reverse();
    }
    // The next call boxes its index before it passes the accumulator on.
    let kept_acc = KeptValue::new(caller)?;
    for (index, elem) in indexed {
        acc = f.call(caller, Some(acc), elem, index).await?;
        kept_acc.set(caller, acc)?;
    }
    Ok(acc)
}

/// Index of the first (or, with `reverse`, last) element matching `pred`.
async fn find_match(
    caller: &mut Caller<'_, StoreData>,
    array: Val,
    elements: &[Val],
    pred: &Closure,
    reverse: bool,
) -> wasmtime::Result<Option<usize>> {
    let pred = ElementCallback::new(caller, pred, Some(array))?;
    let order: Vec<usize> = if reverse {
        (0..elements.len()).rev().collect()
    } else {
        (0..elements.len()).collect()
    };
    for i in order {
        if pred.test(caller, elements[i], i).await? {
            return Ok(Some(i));
        }
    }
    Ok(None)
}

async fn some(
    caller: &mut Caller<'_, StoreData>,
    array: Val,
    elements: Vec<Val>,
    pred: &Closure,
) -> wasmtime::Result<bool> {
    let pred = ElementCallback::new(caller, pred, Some(array))?;
    for (index, elem) in elements.into_iter().enumerate() {
        if pred.test(caller, elem, index).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn every(
    caller: &mut Caller<'_, StoreData>,
    array: Val,
    elements: Vec<Val>,
    pred: &Closure,
) -> wasmtime::Result<bool> {
    let pred = ElementCallback::new(caller, pred, Some(array))?;
    for (index, elem) in elements.into_iter().enumerate() {
        if !pred.test(caller, elem, index).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Flatten without native recursion; each frame retains its unvisited siblings.
/// Bound nesting independently of the requested flattening depth.
fn flat_into(
    caller: &mut Caller<'_, StoreData>,
    elements: Vec<Val>,
    depth: i32,
    out: &mut Vec<Val>,
) -> wasmtime::Result<()> {
    let mut frames = vec![(elements.into_iter(), depth)];
    while let Some((elements, depth)) = frames.last_mut() {
        let Some(elem) = elements.next() else {
            frames.pop();
            continue;
        };
        let depth = *depth;
        if depth > 0 && is_array(caller, &elem)? {
            if frames.len() >= crate::runtime::MAX_VTABLE_WALK_DEPTH as usize {
                return Err(crate::runtime::host::range_error(format!(
                    "Array#flat exceeds {} levels of nesting; flatten fewer levels",
                    crate::runtime::MAX_VTABLE_WALK_DEPTH,
                )));
            }
            let sub = read_array(caller, &elem, "Array#flat")?;
            frames
                .try_reserve(1)
                .map_err(crate::runtime::host::fatal_host_error)?;
            frames.push((sub.into_iter(), depth - 1));
        } else {
            out.try_reserve(1)
                .map_err(crate::runtime::host::fatal_host_error)?;
            out.push(elem);
        }
    }
    Ok(())
}

async fn flat_map(
    caller: &mut Caller<'_, StoreData>,
    array: Val,
    elements: Vec<Val>,
    f: &Closure,
) -> wasmtime::Result<Vec<Val>> {
    let f = ElementCallback::new(caller, f, Some(array))?;
    let kept_mapped = KeptValue::new(caller)?;
    let mut out = KeptValues::with_capacity(caller, elements.len())?;
    for (index, elem) in elements.into_iter().enumerate() {
        let mapped = f.call(caller, None, elem, index).await?;
        // The callback may reuse the array it returns, so its elements are
        // kept themselves; the array holds them while room is made.
        kept_mapped.set(caller, mapped)?;
        if is_array(caller, &mapped)? {
            let flattened = read_array(caller, &mapped, "Array#flatMap callback result")?;
            out.extend(caller, &flattened)?;
        } else {
            out.extend(caller, &[mapped])?;
        }
    }
    Ok(out.values().to_vec())
}

// ---------------------------------------------------------------------------
// Iterators (keys / values / entries)
// ---------------------------------------------------------------------------

/// One step of an Array iterator: the boxed index + element at `pos`. Re-reads
/// the live backing each call, so a `push` mid-iteration is observed. `payload`
/// is the `$Array` wrapper itself (not its raw backing), passed through the
/// shared cursor by [`make_index_iterator`].
fn array_step(
    caller: &mut Caller<'_, StoreData>,
    payload: &Val,
    pos: i32,
) -> wasmtime::Result<Option<(Val, Val)>> {
    let storage = crate::runtime::array_storage::ArrayStorage::read(caller, payload)?;
    let backing = storage.backing;
    if pos < 0 || pos as u32 >= storage.len {
        return Ok(None);
    }
    let elem = backing.get(&mut *caller, pos as u32)?;
    let idx = box_number(caller, pos as f64)?;
    Ok(Some((idx, elem)))
}

pub fn values(caller: &mut Caller<'_, StoreData>, array: &Val) -> wasmtime::Result<Val> {
    make_index_iterator(
        caller,
        IteratorSource::Array,
        *array,
        IterKind::Values,
        array_step,
    )
}

fn keys(caller: &mut Caller<'_, StoreData>, array: &Val) -> wasmtime::Result<Val> {
    make_index_iterator(
        caller,
        IteratorSource::Array,
        *array,
        IterKind::Keys,
        array_step,
    )
}

fn entries(caller: &mut Caller<'_, StoreData>, array: &Val) -> wasmtime::Result<Val> {
    make_index_iterator(
        caller,
        IteratorSource::Array,
        *array,
        IterKind::Entries,
        array_step,
    )
}

// ---------------------------------------------------------------------------
// `ArrayConstructor` statics
// ---------------------------------------------------------------------------

/// `new Array(...args)`: an array of `args`, unless `args` is a single number,
/// which JavaScript takes as a length. That makes holes, which an array here
/// can't hold, so any length but 0 throws. A front end rejects such a call
/// where the types show it; through a value's own construct signature
/// (`new (...items: number[]) => number[]`) they don't.
fn construct(caller: &mut Caller<'_, StoreData>, args: &[Val]) -> wasmtime::Result<Val> {
    let number = intrinsic_types(&mut *caller)?.boxed_number.clone();
    if let [length] = args
        && super::collection::is_a(caller, length, &number)?
    {
        let length = crate::runtime::host::read_boxed_number(caller, length, "new Array")?;
        if valid_length(length)? != 0 {
            return Err(crate::runtime::host::type_error(format!(
                "`new Array({length})` makes an array of holes, which arrays cannot have"
            )));
        }
        return build_array(caller, &[]);
    }
    build_array(caller, args)
}

/// The `new Array(length)` of `new Array(length).fill(value)`: `length` slots
/// holding `undefined`, where JavaScript leaves holes. The array's element type
/// need not admit `undefined`, so a front end calls this only as the receiver
/// of a `fill` that overwrites every slot. As a call of its own, it throws for
/// an invalid length before the fill value is evaluated, as JavaScript does.
fn with_length(caller: &mut Caller<'_, StoreData>, length: f64) -> wasmtime::Result<Val> {
    let length = valid_length(length)?;
    if i32::try_from(length).is_err() {
        // A valid length, but more slots than any GC heap holds.
        return Err(wasmtime::Error::msg(format!("array length {length}"))
            .context(crate::runtime::limits::MemoryExhausted));
    }
    let missing = super::undefined::value(caller)?;
    let array = write_submilli_array_struct(caller, &[])?;
    ArrayStorage::from_struct(caller, array)?.resize(caller, length as usize, missing)?;
    Ok(Val::AnyRef(Some(array.to_anyref())))
}

/// `ArrayConstructor#from(src, mapFn?) -> T[]`. Materializes any iterable
/// (mirroring the Wasm `collect_iterable`): an `$Array` → its elements; a
/// `$string` → code points; a `$Map` → `[key, value]` pairs via its `entries()`
/// cursor; a `$Set` → its `values()` cursor; any other value → drive the
/// iterator protocol (an `iterator()` method if present, else the value itself).
/// `mapFn` (arity-1) applies per element on every path, interleaved with
/// iteration like the Wasm body.
pub(super) async fn from(
    caller: &mut Caller<'_, StoreData>,
    src: &Val,
    map_fn: &Val,
) -> wasmtime::Result<Val> {
    use crate::runtime::prelude::closure;
    use crate::runtime::prelude::collection::{
        is_a, iterator_result_value, object_field, string_code_points,
    };

    let map_closure = if super::undefined::is_undefined(caller, map_fn)? {
        None
    } else {
        Some(closure::read_callback(caller, map_fn, "Array.from mapFn")?)
    };
    let map_fn = match &map_closure {
        Some(c) => Some(ElementCallback::new(caller, c, None)?),
        None => None,
    };
    let intr = intrinsic_types(&mut *caller)?;
    let mut out = KeptValues::with_capacity(caller, 0)?;

    if is_a(caller, src, &intr.array)? {
        // Drive the live backing like the `values` cursor (`array_step`): re-read
        // length and element each step, so a `mapFn` that appends to the source
        // mid-iteration is observed — snapshotting would drop those elements.
        let mut pos: u32 = 0;
        loop {
            let storage = crate::runtime::array_storage::ArrayStorage::read(caller, src)?;
            let backing = storage.backing;
            if pos >= storage.len {
                break;
            }
            out.reserve(caller, 1)?;
            let elem = backing.get(&mut *caller, pos)?;
            let mapped = apply_map(caller, &map_fn, elem, out.values().len()).await?;
            out.push(caller, mapped)?;
            pos += 1;
        }
        return build_array(caller, out.values());
    }
    if is_a(caller, src, &intr.string)? {
        let cps = string_code_points(caller, src)?;
        out.reserve(caller, cps.len())?;
        for cp in cps {
            let mapped = apply_map(caller, &map_fn, cp, out.values().len()).await?;
            out.push(caller, mapped)?;
        }
        return build_array(caller, out.values());
    }

    // The iterator, each object its `next()` returns, and a value a getter
    // yields come from guest calls.
    let kept_iterator = KeptValue::new(caller)?;
    let kept_result = KeptValue::new(caller)?;
    let kept_value = KeptValue::new(caller)?;
    // A subclass may override its iteration, so only an exact `Map` or `Set`
    // takes the direct cursor.
    let it = if super::map::is_exact_map(caller, src)? {
        super::map::entries(caller, src)?
    } else if super::set::is_exact_set(caller, src)? {
        super::set::values(caller, src)?
    } else if is_a(caller, src, &intr.uint8_array)? {
        super::uint8array::values(caller, src)?
    } else if let Some(iter_method) = object_field(caller, src, "iterator")? {
        let c = closure::read(caller, &iter_method, "Array.from iterable")?;
        c.call_with_receiver(caller, *src, &[]).await?
    } else if object_field(caller, src, "next")?.is_none()
        && let Some(length) = object_field(caller, src, "length")?
    {
        let length = array_like_length(caller, &length)?;
        for index in 0..length {
            out.reserve(caller, 1)?;
            let hole = super::undefined::value(caller)?;
            let mapped = apply_map(caller, &map_fn, hole, index).await?;
            out.push(caller, mapped)?;
        }
        return build_array(caller, out.values());
    } else {
        *src
    };
    kept_iterator.set(caller, it)?;

    let next = object_field(caller, &it, "next")?
        .ok_or_else(|| wasmtime::Error::msg("Array.from: source is not iterable"))?;
    let next_closure = closure::read(caller, &next, "Array.from iterator")?;
    loop {
        out.reserve(caller, 1)?;
        let result = next_closure.call_with_receiver(caller, it, &[]).await?;
        kept_result.set(caller, result)?;
        let Some(value) = iterator_result_value(caller, &result, &kept_value).await? else {
            break;
        };
        let mapped = apply_map(caller, &map_fn, value, out.values().len()).await?;
        out.push(caller, mapped)?;
    }
    build_array(caller, out.values())
}

/// An array-like's `length` as JavaScript's `ToLength` reads it for
/// `Array.from`: truncated toward zero, with `NaN` and negatives as `0`. A
/// length past the largest array is a `RangeError`.
fn array_like_length(caller: &mut Caller<'_, StoreData>, length: &Val) -> wasmtime::Result<usize> {
    let not_a_number = || wasmtime::Error::msg("Array.from: `length` is not a number");
    let Val::AnyRef(Some(any)) = length else {
        return Err(not_a_number());
    };
    let st = any.as_struct(&mut *caller)?.ok_or_else(not_a_number)?;
    let Val::F64(bits) = st.field(&mut *caller, 1)? else {
        return Err(not_a_number());
    };
    let length = f64::from_bits(bits);
    if length.is_nan() || length <= 0.0 {
        return Ok(0);
    }
    let length = length.trunc();
    let invalid = || crate::runtime::host::range_error("Invalid array length");
    if length > f64::from(u32::MAX) {
        return Err(invalid());
    }
    usize::try_from(length as u32).map_err(|_| invalid())
}

async fn apply_map(
    caller: &mut Caller<'_, StoreData>,
    map_fn: &Option<ElementCallback<'_>>,
    value: Val,
    index: usize,
) -> wasmtime::Result<Val> {
    match map_fn {
        Some(f) => f.call(caller, None, value, index).await,
        None => Ok(value),
    }
}
