//! WasmGC marshalling for `submilli:csv`: shared immutable header `$string`s,
//! hoisted `StringMarshaler`, per-row `RootScope`, and incremental native chunk drops.

use std::sync::Arc;

use wasmtime::{ArrayRef, ArrayRefPre, Caller, StructRef, StructRefPre, Val};

use crate::runtime::StoreData;
use crate::runtime::fuel;
use crate::runtime::host::{
    fatal_host_error, host_array_vtable, host_object_vtable, host_string_vtable,
    write_submilli_string_struct,
};
use crate::runtime::intrinsic_types::intrinsic_types;
use crate::runtime::limits::HostBytes;
use crate::stdlib::abi;

use super::parser::CsvTable;
use super::{next_capacity_delta, reserve_tracked_vec};

const INTERN_SLOTS: usize = 4096;
const INTERN_MAX_LEN: usize = 64;
const INTERN_MIN_ROWS: usize = 32;

pub(super) fn marshal_rows(
    caller: &mut Caller<'_, StoreData>,
    table: CsvTable,
) -> wasmtime::Result<Val> {
    let total_rows = table.total_rows;
    if total_rows == 0 {
        return abi::new_array(caller, &[]);
    }

    let total_rows_u32 = crate::runtime::array_storage::checked_length(total_rows)?;
    let (array_pre, raw_array_pre) = array_abi_pres(caller)?;
    let array_vtable = host_array_vtable(caller)?;
    let mut strings = StringMarshaler::new(caller, &raw_array_pre, total_rows >= INTERN_MIN_ROWS)?;

    // Charge outer array elements upfront and pre-allocate the outer backing array so
    // each row can be built inside its own `RootScope` and stored directly without
    // keeping hundreds of thousands of temporary `Rooted` handles alive.
    fuel::charge(&mut *caller, fuel::ELEM, u64::from(total_rows_u32))?;
    let outer_raw = ArrayRef::new(
        &mut *caller,
        &raw_array_pre,
        &Val::AnyRef(None),
        total_rows_u32,
    )?;

    let mut cell_vals: Vec<Val> = Vec::new();
    let mut cell_memory = HostBytes::new(&caller.data().tenant_limits, 0)?;
    let mut out_idx: u32 = 0;

    for chunk in table.chunks {
        if chunk.field_ends_le.len() % 4 != 0 || chunk.row_ends_le.len() % 4 != 0 {
            return Err(fatal_host_error("csv chunk offset table is misaligned"));
        }
        let row_count = chunk.row_count();
        let field_count = chunk.field_count();
        let data_bytes = chunk.data.len() as u64;
        fuel::charge(&mut *caller, fuel::SCAN, data_bytes)?;
        fuel::charge(&mut *caller, fuel::COPY, data_bytes)?;
        fuel::charge(
            &mut *caller,
            fuel::ELEM,
            (field_count.max(row_count)) as u64,
        )?;

        let mut prev_row_end: usize = 0;
        let mut prev_data_end: usize = 0;

        for r in 0..row_count {
            if out_idx >= total_rows_u32 {
                return Err(fatal_host_error("csv chunk row count exceeds total_rows"));
            }
            let field_end = read_u32_le(&chunk.row_ends_le, r)?;
            if field_end < prev_row_end {
                return Err(fatal_host_error("csv chunk row offsets are not monotonic"));
            }
            let row_len = field_end - prev_row_end;
            let row_len_u32 = crate::runtime::array_storage::checked_length(row_len)?;
            cell_vals.clear();
            reserve_tracked_vec(
                &mut cell_vals,
                row_len,
                &mut cell_memory,
                &caller.data().tenant_limits,
            )?;

            {
                let mut scope = wasmtime::RootScope::new(&mut *caller);
                for f in prev_row_end..field_end {
                    let data_end = read_u32_le(&chunk.field_ends_le, f)?;
                    let field_str = chunk
                        .data
                        .get(prev_data_end..data_end)
                        .ok_or_else(|| fatal_host_error("csv chunk field bounds invalid"))?;
                    prev_data_end = data_end;
                    cell_vals.push(strings.make_string(&mut scope, field_str)?);
                }
                let row_raw = ArrayRef::new_fixed(&mut scope, &raw_array_pre, &cell_vals)?;
                let row_arr = StructRef::new(
                    &mut scope,
                    &array_pre,
                    &[
                        array_vtable,
                        Val::AnyRef(Some(row_raw.to_anyref())),
                        Val::I32(row_len_u32 as i32),
                    ],
                )?;
                outer_raw.set(&mut scope, out_idx, Val::AnyRef(Some(row_arr.to_anyref())))?;
                cell_vals.clear();
            }

            prev_row_end = field_end;
            out_idx += 1;
        }
        // `chunk` drops here, immediately refunding its native `HostBytes`.
    }

    if out_idx != total_rows_u32 {
        return Err(fatal_host_error("csv chunk row count mismatch"));
    }
    drop(cell_vals);
    drop(cell_memory);
    drop(strings);
    let outer = StructRef::new(
        &mut *caller,
        &array_pre,
        &[
            array_vtable,
            Val::AnyRef(Some(outer_raw.to_anyref())),
            Val::I32(total_rows_u32 as i32),
        ],
    )?;
    Ok(Val::AnyRef(Some(outer.to_anyref())))
}

pub(super) fn marshal_records(
    caller: &mut Caller<'_, StoreData>,
    table: CsvTable,
) -> wasmtime::Result<Val> {
    let total_rows = table.total_rows;
    if total_rows == 0 {
        return abi::new_array(caller, &[]);
    }

    let total_rows_u32 = crate::runtime::array_storage::checked_length(total_rows)?;
    let col_count = table.headers.len();
    let (array_pre, raw_array_pre) = array_abi_pres(caller)?;
    let array_vtable = host_array_vtable(caller)?;
    let mut strings = StringMarshaler::new(caller, &raw_array_pre, total_rows >= INTERN_MIN_ROWS)?;

    // Allocate the K immutable header `$string` Vals ONCE outside the row loop.
    let mut header_vals = Vec::new();
    let header_val_bytes = col_count
        .checked_mul(std::mem::size_of::<Val>())
        .ok_or_else(|| fatal_host_error("csv header vals overflow"))?;
    let _header_val_memory = HostBytes::new(&caller.data().tenant_limits, header_val_bytes as u64)?;
    header_vals
        .try_reserve_exact(col_count)
        .map_err(fatal_host_error)?;
    for header in &table.headers {
        header_vals.push(Val::AnyRef(Some(
            write_submilli_string_struct(caller, header)?.to_anyref(),
        )));
    }
    // Release native header strings & their HostBytes before allocating row objects.
    let chunks = table.chunks;
    drop(table.headers);
    drop(table._header_memory);

    // Pre-create array/struct templates and vtable ONCE outside the row loop.
    let intr = intrinsic_types(&mut *caller)?;
    let names_pre = ArrayRefPre::new(&mut *caller, intr.field_names.clone());
    let values_pre = ArrayRefPre::new(&mut *caller, intr.object_fields.clone());
    let obj_pre = StructRefPre::new(&mut *caller, intr.object_shape.clone());
    let obj_vtable = host_object_vtable(caller)?;

    fuel::charge(&mut *caller, fuel::ELEM, u64::from(total_rows_u32))?;
    let outer_raw = ArrayRef::new(
        &mut *caller,
        &raw_array_pre,
        &Val::AnyRef(None),
        total_rows_u32,
    )?;

    let row_val_bytes = col_count
        .checked_mul(std::mem::size_of::<Val>())
        .ok_or_else(|| fatal_host_error("csv row values buffer overflow"))?;
    let _row_val_memory = HostBytes::new(&caller.data().tenant_limits, row_val_bytes as u64)?;
    let mut row_values = Vec::new();
    row_values
        .try_reserve_exact(col_count)
        .map_err(fatal_host_error)?;
    let mut out_idx: u32 = 0;

    for chunk in chunks {
        if chunk.field_ends_le.len() % 4 != 0 || chunk.row_ends_le.len() % 4 != 0 {
            return Err(fatal_host_error("csv chunk offset table is misaligned"));
        }
        let row_count = chunk.row_count();
        let data_bytes = chunk.data.len() as u64;
        fuel::charge(&mut *caller, fuel::SCAN, data_bytes)?;
        fuel::charge(&mut *caller, fuel::COPY, data_bytes)?;
        fuel::charge(
            &mut *caller,
            fuel::ELEM,
            (row_count.saturating_mul(col_count.max(1))) as u64,
        )?;

        let mut prev_row_end: usize = 0;
        let mut prev_data_end: usize = 0;

        for r in 0..row_count {
            if out_idx >= total_rows_u32 {
                return Err(fatal_host_error(
                    "csv record chunk row count exceeds total_rows",
                ));
            }
            let field_end = read_u32_le(&chunk.row_ends_le, r)?;
            if field_end < prev_row_end || field_end - prev_row_end != col_count {
                return Err(fatal_host_error(
                    "csv record chunk row width does not match header count",
                ));
            }
            row_values.clear();
            {
                let mut scope = wasmtime::RootScope::new(&mut *caller);
                for f in prev_row_end..field_end {
                    let data_end = read_u32_le(&chunk.field_ends_le, f)?;
                    let field_str = chunk
                        .data
                        .get(prev_data_end..data_end)
                        .ok_or_else(|| fatal_host_error("csv chunk field bounds invalid"))?;
                    prev_data_end = data_end;
                    row_values.push(strings.make_string(&mut scope, field_str)?);
                }

                // Fresh per-row `names` and `values` ArrayRefs so dynamic property mutations
                // on one record never alias another record's shape, while sharing the immutable
                // header `$string` references.
                let names = ArrayRef::new_fixed(&mut scope, &names_pre, &header_vals)?;
                let values = ArrayRef::new_fixed(&mut scope, &values_pre, &row_values)?;
                let object = StructRef::new(
                    &mut scope,
                    &obj_pre,
                    &[
                        obj_vtable,
                        Val::AnyRef(Some(names.to_anyref())),
                        Val::AnyRef(Some(values.to_anyref())),
                        Val::AnyRef(None),
                    ],
                )?;
                outer_raw.set(&mut scope, out_idx, Val::AnyRef(Some(object.to_anyref())))?;
                row_values.clear();
            }

            prev_row_end = field_end;
            out_idx += 1;
        }
        // `chunk` drops here, immediately refunding its native `HostBytes`.
    }

    if out_idx != total_rows_u32 {
        return Err(fatal_host_error("csv record chunk row count mismatch"));
    }
    drop(row_values);
    drop(_row_val_memory);
    drop(strings);
    let outer = StructRef::new(
        &mut *caller,
        &array_pre,
        &[
            array_vtable,
            Val::AnyRef(Some(outer_raw.to_anyref())),
            Val::I32(total_rows_u32 as i32),
        ],
    )?;
    Ok(Val::AnyRef(Some(outer.to_anyref())))
}

/// One slot in the fixed-size direct-mapped short-string interning table.
#[derive(Clone, Copy)]
struct InternKey {
    occupied: bool,
    len: u8,
    bytes: [u8; INTERN_MAX_LEN],
}

impl InternKey {
    const EMPTY: Self = Self {
        occupied: false,
        len: 0,
        bytes: [0; INTERN_MAX_LEN],
    };

    fn matches(&self, raw: &[u8]) -> bool {
        self.occupied
            && usize::from(self.len) == raw.len()
            && self.bytes.get(..raw.len()) == Some(raw)
    }

    fn set(&mut self, raw: &[u8]) {
        if let Some(dst) = self.bytes.get_mut(..raw.len()) {
            dst.copy_from_slice(raw);
            self.len = raw.len() as u8;
            self.occupied = true;
        }
    }
}

/// Direct-mapped cache of immutable `$string` values stored inside a single outer-scope
/// WasmGC `ArrayRef` so repeated categorical/enum/date/currency cells share one `$string`
/// without pinning thousands of host `Rooted` handles.
struct StringInterner {
    keys: Vec<InternKey>,
    vals: wasmtime::Rooted<ArrayRef>,
    _memory: HostBytes,
}

impl StringInterner {
    fn new(
        caller: &mut Caller<'_, StoreData>,
        raw_array_pre: &ArrayRefPre,
    ) -> wasmtime::Result<Self> {
        let key_bytes = INTERN_SLOTS.saturating_mul(std::mem::size_of::<InternKey>());
        let memory = HostBytes::new(&caller.data().tenant_limits, key_bytes as u64)?;
        let mut keys = Vec::new();
        keys.try_reserve_exact(INTERN_SLOTS)
            .map_err(fatal_host_error)?;
        keys.resize(INTERN_SLOTS, InternKey::EMPTY);
        let vals = ArrayRef::new(
            &mut *caller,
            raw_array_pre,
            &Val::AnyRef(None),
            INTERN_SLOTS as u32,
        )?;
        Ok(Self {
            keys,
            vals,
            _memory: memory,
        })
    }

    fn slot_index(raw: &[u8]) -> usize {
        // 64-bit FNV-1a hash folded to the power-of-two table size.
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in raw {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        ((h ^ (h >> 32)) as usize) & (INTERN_SLOTS - 1)
    }
}

/// Hoisted WasmGC string handles + reusable UTF-16 scratch buffer + optional short-string
/// interner so marshalling tens of thousands of cells avoids per-cell `Vec<u16>` heap
/// allocations, `Arc` clones, vtable lookups, and redundant duplicate `$string` GC objects.
struct StringMarshaler {
    code_units_pre: Arc<ArrayRefPre>,
    string_pre: Arc<StructRefPre>,
    string_vtable: Val,
    empty_str: Val,
    utf16_scratch: Vec<u16>,
    scratch_memory: HostBytes,
    interner: Option<StringInterner>,
}

impl StringMarshaler {
    fn new(
        caller: &mut Caller<'_, StoreData>,
        raw_array_pre: &ArrayRefPre,
        enable_interning: bool,
    ) -> wasmtime::Result<Self> {
        let (code_units_pre, string_pre) = {
            let abi = caller
                .data()
                .host_abi
                .as_ref()
                .ok_or_else(|| fatal_host_error("host_abi unset (prelude not instantiated)"))?;
            (Arc::clone(&abi.code_units_pre), Arc::clone(&abi.string_pre))
        };
        let string_vtable = host_string_vtable(caller)?;
        let empty_str = Val::AnyRef(Some(write_submilli_string_struct(caller, "")?.to_anyref()));
        let scratch_memory = HostBytes::new(&caller.data().tenant_limits, 0)?;
        let interner = if enable_interning {
            Some(StringInterner::new(caller, raw_array_pre)?)
        } else {
            None
        };
        Ok(Self {
            code_units_pre,
            string_pre,
            string_vtable,
            empty_str,
            utf16_scratch: Vec::new(),
            scratch_memory,
            interner,
        })
    }

    fn make_string(
        &mut self,
        mut ctx: impl wasmtime::AsContextMut<Data = StoreData>,
        text: &str,
    ) -> wasmtime::Result<Val> {
        if text.is_empty() {
            return Ok(self.empty_str);
        }
        let raw_bytes = text.as_bytes();
        let intern_slot = if raw_bytes.len() <= INTERN_MAX_LEN
            && let Some(interner) = self.interner.as_ref()
        {
            let idx = StringInterner::slot_index(raw_bytes);
            if interner
                .keys
                .get(idx)
                .is_some_and(|slot| slot.matches(raw_bytes))
            {
                return interner.vals.get(&mut ctx, idx as u32);
            }
            Some(idx)
        } else {
            None
        };

        self.utf16_scratch.clear();
        let needed = text.len();
        let old_cap = self.utf16_scratch.capacity();
        if needed > old_cap {
            let delta = next_capacity_delta(old_cap, needed).saturating_mul(2);
            self.scratch_memory
                .grow(&ctx.as_context().data().tenant_limits, delta as u64)?;
            self.utf16_scratch
                .try_reserve(needed)
                .map_err(fatal_host_error)?;
        }
        if text.is_ascii() {
            self.utf16_scratch.extend(text.bytes().map(u16::from));
        } else {
            self.utf16_scratch.extend(text.encode_utf16());
        }
        let raw =
            ArrayRef::new_from_i16_slice(&mut ctx, &self.code_units_pre, &self.utf16_scratch)?;
        let st = StructRef::new(
            &mut ctx,
            &self.string_pre,
            &[
                self.string_vtable,
                Val::AnyRef(Some(raw.to_anyref())),
                Val::I64(0),
            ],
        )?;
        let val = Val::AnyRef(Some(st.to_anyref()));

        if let Some(idx) = intern_slot
            && let Some(interner) = self.interner.as_mut()
            && let Some(slot) = interner.keys.get_mut(idx)
        {
            interner.vals.set(&mut ctx, idx as u32, val)?;
            slot.set(raw_bytes);
        }
        Ok(val)
    }
}

fn array_abi_pres(
    caller: &Caller<'_, StoreData>,
) -> wasmtime::Result<(Arc<StructRefPre>, Arc<ArrayRefPre>)> {
    let abi = caller
        .data()
        .host_abi
        .as_ref()
        .ok_or_else(|| fatal_host_error("host_abi unset (prelude not instantiated)"))?;
    Ok((Arc::clone(&abi.array_pre), Arc::clone(&abi.raw_array_pre)))
}

fn read_u32_le(bytes: &[u8], index: usize) -> wasmtime::Result<usize> {
    let start = index
        .checked_mul(4)
        .ok_or_else(|| fatal_host_error("csv table offset overflow"))?;
    let end = start
        .checked_add(4)
        .ok_or_else(|| fatal_host_error("csv table offset overflow"))?;
    let slice = bytes
        .get(start..end)
        .ok_or_else(|| fatal_host_error("csv table offset out of bounds"))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| fatal_host_error("csv table offset slice length"))?;
    usize::try_from(u32::from_le_bytes(arr)).map_err(fatal_host_error)
}
