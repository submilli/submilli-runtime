//! `submilli:csv` — RFC 4180 CSV codec (parsing, streaming VFS reads, and serialization).
//!
//! Pure Rust host functions built on a single streaming `csv_core::Reader` state
//! machine (`Terminator::CRLF`) for both in-memory (`parseRows` / `parseRecords`)
//! and file-backed (`readRows` / `readRecords`) operations, plus `csv::WriterBuilder`
//! for `stringify`.
//!
//! `readRows` and `readRecords` gate under `fs.read { path }` before inspecting
//! options or touching disk, then stream stateless 256 KiB VFS chunks inside
//! `runtime_effects::execute` so durable replay never re-reads disk or double-charges
//! I/O or parse fuel.

pub mod declaration;
mod install;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::Arc;

use csv_core::ReadFieldResult;
use wasmtime::{ArrayRef, ArrayRefPre, Caller, StructRef, StructRefPre, Val};

use crate::runtime::StoreData;
use crate::runtime::array_storage::ArrayStorage;
use crate::runtime::call_log::{Payload, Side, record_payload};
use crate::runtime::effects as runtime_effects;
use crate::runtime::fuel;
use crate::runtime::host::{
    fatal_host_error, host_array_vtable, host_object_vtable, host_string_vtable, range_error,
    read_boxed_number, read_string_arg, string_code_unit_len, type_error,
    write_submilli_string_struct,
};
use crate::runtime::intrinsic_types::intrinsic_types;
use crate::runtime::limits::{HostBytes, TenantLimits};
use crate::runtime::prelude::collection::is_a;
use crate::runtime::prelude::object;
use crate::runtime::prelude::undefined::is_undefined;
use crate::stdlib::abi;
use crate::stdlib::fs::backend_error;
use crate::stdlib::http::present_field;
use crate::stdlib::shared::{check_and_approve_call, truncated};

pub const MODULE_NAME: &str = "submilli:csv";

pub use declaration::package_declaration;
pub use install::install;

/// Hard ceiling on retained CSV output bytes, safely below `effects::MAX_OUTCOME_BYTES` (64 MiB).
const MAX_RETAINED_OUTPUT_BYTES: u64 = 48 * 1024 * 1024;

/// Maximum UTF-16 code units a string built by `stringify` may produce (matches prelude string cap).
const MAX_STRINGIFY_BYTES: u64 = 32 * 1024 * 1024;

/// Stateless VFS read chunk size for `readRows` / `readRecords`.
const READ_CHUNK_BYTES: u64 = 256 * 1024;

/// In-memory parse slice size so `parse*` stops charging `PARSE` fuel early when `limit` hits.
const PARSE_SLICE_BYTES: usize = 64 * 1024;

/// Stack scratch buffer size for `csv_core::Reader::read_field`.
const FIELD_SCRATCH_BYTES: usize = 16 * 1024;

/// Soft thresholds for splitting retained rows into `CsvChunk`s so marshalling drops
/// native buffers incrementally as WasmGC values are allocated.
const CHUNK_MAX_ROWS: usize = 2_048;
const CHUNK_MAX_DATA_BYTES: usize = 256 * 1024;

/// Maximum safe integer representable losslessly in JS `number` (`2^53 - 1`).
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Maximum entries accepted in `options.columns`.
const MAX_COLUMNS_OPTION: usize = 16_384;

/// UTF-8 Byte Order Mark (`\u{FEFF}`).
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

// ---------------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ParseOptions {
    delimiter: u8,
    skip_rows: usize,
    offset: usize,
    limit: Option<usize>,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            delimiter: b',',
            skip_rows: 0,
            offset: 0,
            limit: None,
        }
    }
}

#[derive(Default)]
struct RecordOptions {
    parse: ParseOptions,
    columns: Option<Vec<String>>,
    columns_memory: Option<HostBytes>,
}

#[derive(Clone, Copy, Debug)]
struct StringifyOptions {
    delimiter: u8,
    line_ending: csv::Terminator,
}

impl Default for StringifyOptions {
    fn default() -> Self {
        Self {
            delimiter: b',',
            line_ending: csv::Terminator::Any(b'\n'),
        }
    }
}

fn retained_output_ceiling(fs_max_read_size: u64) -> usize {
    let capped = fs_max_read_size.min(MAX_RETAINED_OUTPUT_BYTES);
    usize::try_from(capped).unwrap_or(usize::MAX)
}

fn stringify_output_ceiling(fs_max_read_size: u64) -> usize {
    let capped = fs_max_read_size
        .min(MAX_RETAINED_OUTPUT_BYTES)
        .min(MAX_STRINGIFY_BYTES);
    usize::try_from(capped).unwrap_or(usize::MAX)
}

fn read_delimiter_option(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    op: &str,
) -> wasmtime::Result<u8> {
    let intr = intrinsic_types(&mut *caller)?;
    if !is_a(caller, val, &intr.string)? {
        return Err(type_error(format!(
            "{op}: delimiter must be a single ASCII character string"
        )));
    }
    let units = string_code_unit_len(caller, val, op)?;
    if units != 1 {
        return Err(type_error(format!(
            "{op}: delimiter must be a single ASCII character"
        )));
    }
    let text = read_string_arg(caller, val, op)?;
    let [byte] = text.as_bytes() else {
        return Err(type_error(format!(
            "{op}: delimiter must be a single ASCII character"
        )));
    };
    if !byte.is_ascii() {
        return Err(type_error(format!(
            "{op}: delimiter must be a single ASCII character"
        )));
    }
    if matches!(*byte, b'\r' | b'\n' | b'"') {
        return Err(type_error(format!(
            "{op}: delimiter cannot be CR, LF, or double quote"
        )));
    }
    Ok(*byte)
}

fn read_nonneg_int_option(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    op: &str,
    field: &str,
) -> wasmtime::Result<usize> {
    let intr = intrinsic_types(&mut *caller)?;
    if !is_a(caller, val, &intr.boxed_number)? {
        return Err(type_error(format!("{op}: {field} must be a number")));
    }
    let n = read_boxed_number(caller, val, op)?;
    if !n.is_finite() || !(0.0..=MAX_SAFE_INTEGER).contains(&n) || n.fract() != 0.0 {
        return Err(range_error(format!(
            "{op}: {field} must be a non-negative integer"
        )));
    }
    usize::try_from(n as u64)
        .map_err(|_| range_error(format!("{op}: {field} exceeds supported integer range")))
}

fn read_parse_options(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    op: &str,
) -> wasmtime::Result<ParseOptions> {
    let mut options = ParseOptions::default();
    if is_undefined(caller, val)? {
        return Ok(options);
    }
    object::ensure_plain_data_object(caller, val, &format!("{op} (options)"))?;
    if let Some(v) = present_field(caller, val, "delimiter")? {
        options.delimiter = read_delimiter_option(caller, &v, op)?;
    }
    if let Some(v) = present_field(caller, val, "skipRows")? {
        options.skip_rows = read_nonneg_int_option(caller, &v, op, "skipRows")?;
    }
    if let Some(v) = present_field(caller, val, "offset")? {
        options.offset = read_nonneg_int_option(caller, &v, op, "offset")?;
    }
    if let Some(v) = present_field(caller, val, "limit")? {
        options.limit = Some(read_nonneg_int_option(caller, &v, op, "limit")?);
    }
    Ok(options)
}

fn read_record_options(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    op: &str,
) -> wasmtime::Result<RecordOptions> {
    let parse = read_parse_options(caller, val, op)?;
    if is_undefined(caller, val)? {
        return Ok(RecordOptions {
            parse,
            columns: None,
            columns_memory: None,
        });
    }
    let (columns, columns_memory) = if let Some(v) = present_field(caller, val, "columns")? {
        let (cols, mem) = read_columns_option(caller, &v, op)?;
        (Some(cols), Some(mem))
    } else {
        (None, None)
    };
    Ok(RecordOptions {
        parse,
        columns,
        columns_memory,
    })
}

fn read_columns_option(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    op: &str,
) -> wasmtime::Result<(Vec<String>, HostBytes)> {
    let intr = intrinsic_types(&mut *caller)?;
    if !is_a(caller, val, &intr.array)? {
        return Err(type_error(format!(
            "{op}: columns must be an array of strings"
        )));
    }
    let storage = ArrayStorage::read(caller, val)?;
    let count = storage.len as usize;
    if count > MAX_COLUMNS_OPTION {
        return Err(range_error(format!(
            "{op}: columns exceeds maximum of {MAX_COLUMNS_OPTION} entries"
        )));
    }
    let ceiling = retained_output_ceiling(caller.data().fs_max_read_size);
    let mut memory = HostBytes::new(
        &caller.data().tenant_limits,
        (count.saturating_mul(std::mem::size_of::<String>())) as u64,
    )?;
    let mut columns = Vec::new();
    columns.try_reserve_exact(count).map_err(fatal_host_error)?;
    let mut total_bytes: usize = 0;

    for i in 0..storage.len {
        fuel::charge(&mut *caller, fuel::ELEM, 1)?;
        let elem = storage.backing.get(&mut *caller, i)?;
        if !is_a(caller, &elem, &intr.string)? {
            return Err(type_error(format!(
                "{op}: each entry in columns must be a string"
            )));
        }
        let units = string_code_unit_len(caller, &elem, op)?;
        if total_bytes.saturating_add(units) > ceiling {
            return Err(range_error(format!(
                "{op}: columns option exceeds maximum size of {ceiling} bytes"
            )));
        }
        let name = read_string_arg(caller, &elem, op)?;
        total_bytes = total_bytes
            .checked_add(name.len())
            .filter(|&n| n <= ceiling)
            .ok_or_else(|| {
                range_error(format!(
                    "{op}: columns option exceeds maximum size of {ceiling} bytes"
                ))
            })?;
        memory.grow(&caller.data().tenant_limits, name.len() as u64)?;
        columns.push(name);
    }
    Ok((columns, memory))
}

fn read_stringify_options(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
    op: &str,
) -> wasmtime::Result<StringifyOptions> {
    let mut options = StringifyOptions::default();
    if is_undefined(caller, val)? {
        return Ok(options);
    }
    object::ensure_plain_data_object(caller, val, &format!("{op} (options)"))?;
    if let Some(v) = present_field(caller, val, "delimiter")? {
        options.delimiter = read_delimiter_option(caller, &v, op)?;
    }
    if let Some(v) = present_field(caller, val, "lineEnding")? {
        let intr = intrinsic_types(&mut *caller)?;
        if !is_a(caller, &v, &intr.string)? {
            return Err(type_error(format!(
                "{op}: lineEnding must be \"\\n\" or \"\\r\\n\""
            )));
        }
        let units = string_code_unit_len(caller, &v, op)?;
        if units > 2 {
            return Err(type_error(format!(
                "{op}: lineEnding must be \"\\n\" or \"\\r\\n\""
            )));
        }
        let text = read_string_arg(caller, &v, op)?;
        options.line_ending = match text.as_str() {
            "\n" => csv::Terminator::Any(b'\n'),
            "\r\n" => csv::Terminator::CRLF,
            _ => {
                return Err(type_error(format!(
                    "{op}: lineEnding must be \"\\n\" or \"\\r\\n\""
                )));
            }
        };
    }
    Ok(options)
}

// ---------------------------------------------------------------------------
// Compact chunked table representation (serializable for durable replay)
// ---------------------------------------------------------------------------

#[derive(serde::Serialize, serde::Deserialize)]
struct CsvChunk {
    /// Concatenated UTF-8 field text for all rows in this chunk.
    data: String,
    /// Little-endian `u32` byte-end offsets into `data`, one per retained field.
    #[serde(with = "runtime_effects::binary")]
    field_ends_le: Vec<u8>,
    /// Little-endian `u32` field-end counts into `field_ends_le`, one per retained row.
    #[serde(with = "runtime_effects::binary")]
    row_ends_le: Vec<u8>,
    /// Native working memory admitted for this chunk; refunded automatically on Drop.
    #[serde(skip)]
    memory: Option<HostBytes>,
}

impl CsvChunk {
    fn new(limits: &TenantLimits) -> wasmtime::Result<Self> {
        Ok(Self {
            data: String::new(),
            field_ends_le: Vec::new(),
            row_ends_le: Vec::new(),
            memory: Some(HostBytes::new(limits, 0)?),
        })
    }

    fn row_count(&self) -> usize {
        self.row_ends_le.len() / 4
    }

    fn field_count(&self) -> usize {
        self.field_ends_le.len() / 4
    }

    fn is_empty(&self) -> bool {
        self.row_ends_le.is_empty()
    }

    fn is_full(&self) -> bool {
        self.row_count() >= CHUNK_MAX_ROWS || self.data.len() >= CHUNK_MAX_DATA_BYTES
    }

    fn push_field(
        &mut self,
        text: &str,
        limits: &TenantLimits,
        retained_bytes: &mut usize,
        max_retained: usize,
        op: &str,
    ) -> wasmtime::Result<()> {
        let delta = text.len().saturating_add(4);
        check_retained_budget(*retained_bytes, delta, max_retained, op)?;

        let new_data_len = self
            .data
            .len()
            .checked_add(text.len())
            .ok_or_else(|| range_error(format!("{op}: output exceeds retained size limit")))?;
        let data_end = u32::try_from(new_data_len)
            .map_err(|_| range_error(format!("{op}: output exceeds retained size limit")))?;

        self.reserve_for_field(text.len(), limits)?;
        self.data.push_str(text);
        self.field_ends_le
            .extend_from_slice(&data_end.to_le_bytes());
        *retained_bytes = retained_bytes.saturating_add(delta);
        Ok(())
    }

    fn push_row_end(
        &mut self,
        limits: &TenantLimits,
        retained_bytes: &mut usize,
        max_retained: usize,
        op: &str,
    ) -> wasmtime::Result<()> {
        check_retained_budget(*retained_bytes, 4, max_retained, op)?;
        let field_end = u32::try_from(self.field_count())
            .map_err(|_| range_error(format!("{op}: output exceeds retained size limit")))?;

        let old_cap = self.row_ends_le.capacity();
        if old_cap.saturating_sub(self.row_ends_le.len()) < 4 {
            let growth = next_capacity_delta(old_cap, self.row_ends_le.len().saturating_add(4));
            if let Some(mem) = self.memory.as_mut() {
                mem.grow(limits, growth as u64)?;
            }
            self.row_ends_le.try_reserve(4).map_err(fatal_host_error)?;
        }
        self.row_ends_le.extend_from_slice(&field_end.to_le_bytes());
        *retained_bytes = retained_bytes.saturating_add(4);
        Ok(())
    }

    fn reserve_for_field(
        &mut self,
        text_len: usize,
        limits: &TenantLimits,
    ) -> wasmtime::Result<()> {
        let mut extra_bytes: usize = 0;

        let data_old_cap = self.data.capacity();
        let data_need = self.data.len().saturating_add(text_len);
        let need_data_reserve = data_need > data_old_cap;
        if need_data_reserve {
            extra_bytes = extra_bytes.saturating_add(next_capacity_delta(data_old_cap, data_need));
        }

        let ends_old_cap = self.field_ends_le.capacity();
        let ends_need = self.field_ends_le.len().saturating_add(4);
        let need_ends_reserve = ends_need > ends_old_cap;
        if need_ends_reserve {
            extra_bytes = extra_bytes.saturating_add(next_capacity_delta(ends_old_cap, ends_need));
        }

        if extra_bytes > 0
            && let Some(mem) = self.memory.as_mut()
        {
            mem.grow(limits, extra_bytes as u64)?;
        }
        if need_data_reserve {
            self.data.try_reserve(text_len).map_err(fatal_host_error)?;
        }
        if need_ends_reserve {
            self.field_ends_le
                .try_reserve(4)
                .map_err(fatal_host_error)?;
        }
        Ok(())
    }
}

/// Conservative estimate of additional bytes a `Vec`/`String` `try_reserve` will allocate.
fn next_capacity_delta(old_cap: usize, min_needed: usize) -> usize {
    let doubled = old_cap.saturating_mul(2).max(64);
    let target = doubled.max(min_needed);
    target.saturating_sub(old_cap)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CsvTable {
    /// Sorted canonical header names for `*Records`; empty for `*Rows`.
    headers: Vec<String>,
    /// Chunked row data; consumed and dropped chunk-by-chunk during marshalling.
    chunks: Vec<CsvChunk>,
    total_rows: usize,
    #[serde(skip)]
    _header_memory: Option<HostBytes>,
}

impl CsvTable {
    fn empty() -> Self {
        Self {
            headers: Vec::new(),
            chunks: Vec::new(),
            total_rows: 0,
            _header_memory: None,
        }
    }
}

fn check_retained_budget(
    current: usize,
    additional: usize,
    ceiling: usize,
    op: &str,
) -> wasmtime::Result<()> {
    if current
        .checked_add(additional)
        .is_none_or(|next| next > ceiling)
    {
        return Err(range_error(format!(
            "{op}: retained CSV output exceeds limit of {ceiling} bytes"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Unified streaming parser (`csv_core::Reader` with `Terminator::CRLF`)
// ---------------------------------------------------------------------------

enum StreamPhase {
    Bom { buf: [u8; 3], len: usize },
    SkipRows { remaining: usize, pending_cr: bool },
    Csv,
}

enum ParseMode {
    Rows,
    Records {
        requested_columns: Option<Vec<String>>,
        requested_columns_memory: Option<HostBytes>,
        header_resolved: bool,
        raw_headers: Vec<String>,
        canonical_headers: Vec<String>,
        col_to_out_slot: Vec<Option<usize>>,
        row_slots: Vec<Vec<u8>>,
        row_slot_bytes: usize,
        col_index: usize,
    },
}

struct CsvStreamParser {
    op: &'static str,
    phase: StreamPhase,
    skip_rows: usize,
    offset: usize,
    limit: Option<usize>,
    reader: csv_core::Reader,
    mode: ParseMode,
    data_row_index: usize,
    total_rows: usize,
    done: bool,
    current_field: Vec<u8>,
    lossy_scratch: String,
    scratch_memory: HostBytes,
    header_memory: HostBytes,
    current_chunk: CsvChunk,
    chunks: Vec<CsvChunk>,
    retained_bytes: usize,
    max_retained: usize,
}

impl CsvStreamParser {
    fn new_rows(
        op: &'static str,
        options: &ParseOptions,
        max_retained: usize,
        limits: &TenantLimits,
    ) -> wasmtime::Result<Self> {
        let reader = csv_core::ReaderBuilder::new()
            .delimiter(options.delimiter)
            .terminator(csv_core::Terminator::CRLF)
            .build();
        Ok(Self {
            op,
            phase: StreamPhase::Bom {
                buf: [0; 3],
                len: 0,
            },
            skip_rows: options.skip_rows,
            offset: options.offset,
            limit: options.limit,
            reader,
            mode: ParseMode::Rows,
            data_row_index: 0,
            total_rows: 0,
            done: options.limit == Some(0),
            current_field: Vec::new(),
            lossy_scratch: String::new(),
            scratch_memory: HostBytes::new(limits, 0)?,
            header_memory: HostBytes::new(limits, 0)?,
            current_chunk: CsvChunk::new(limits)?,
            chunks: Vec::new(),
            retained_bytes: 0,
            max_retained,
        })
    }

    fn new_records(
        op: &'static str,
        options: RecordOptions,
        max_retained: usize,
        limits: &TenantLimits,
    ) -> wasmtime::Result<Self> {
        let reader = csv_core::ReaderBuilder::new()
            .delimiter(options.parse.delimiter)
            .terminator(csv_core::Terminator::CRLF)
            .build();
        Ok(Self {
            op,
            phase: StreamPhase::Bom {
                buf: [0; 3],
                len: 0,
            },
            skip_rows: options.parse.skip_rows,
            offset: options.parse.offset,
            limit: options.parse.limit,
            reader,
            mode: ParseMode::Records {
                requested_columns: options.columns,
                requested_columns_memory: options.columns_memory,
                header_resolved: false,
                raw_headers: Vec::new(),
                canonical_headers: Vec::new(),
                col_to_out_slot: Vec::new(),
                row_slots: Vec::new(),
                row_slot_bytes: 0,
                col_index: 0,
            },
            data_row_index: 0,
            total_rows: 0,
            done: false,
            current_field: Vec::new(),
            lossy_scratch: String::new(),
            scratch_memory: HostBytes::new(limits, 0)?,
            header_memory: HostBytes::new(limits, 0)?,
            current_chunk: CsvChunk::new(limits)?,
            chunks: Vec::new(),
            retained_bytes: 0,
            max_retained,
        })
    }

    fn is_done(&self) -> bool {
        self.done
    }

    fn feed(&mut self, mut input: &[u8], limits: &TenantLimits) -> wasmtime::Result<()> {
        if self.done || input.is_empty() {
            return Ok(());
        }

        // Phase 1: UTF-8 BOM stripping (works across arbitrary chunk splits).
        if let StreamPhase::Bom { mut buf, mut len } = self.phase {
            while let Some((&byte, rest)) = input.split_first() {
                if UTF8_BOM.get(len).copied() == Some(byte) {
                    if let Some(slot) = buf.get_mut(len) {
                        *slot = byte;
                    }
                    len += 1;
                    input = rest;
                    if len == UTF8_BOM.len() {
                        // Full BOM matched — strip it and move on.
                        self.phase = self.post_bom_phase();
                        break;
                    }
                } else {
                    // Mismatch — flush any buffered BOM prefix bytes, then continue with `input`.
                    self.phase = self.post_bom_phase();
                    if len > 0
                        && let Some(prefix) = buf.get(..len)
                    {
                        self.feed_after_bom(prefix, limits)?;
                    }
                    break;
                }
            }
            if matches!(self.phase, StreamPhase::Bom { .. }) {
                self.phase = StreamPhase::Bom { buf, len };
                return Ok(());
            }
        }

        if !self.done && !input.is_empty() {
            self.feed_after_bom(input, limits)?;
        }
        Ok(())
    }

    fn post_bom_phase(&self) -> StreamPhase {
        if self.skip_rows > 0 {
            StreamPhase::SkipRows {
                remaining: self.skip_rows,
                pending_cr: false,
            }
        } else {
            StreamPhase::Csv
        }
    }

    fn feed_after_bom(&mut self, mut input: &[u8], limits: &TenantLimits) -> wasmtime::Result<()> {
        // Phase 2: Skip `skipRows` physical lines before `csv_core` sees any bytes.
        if let StreamPhase::SkipRows {
            mut remaining,
            mut pending_cr,
        } = self.phase
        {
            let mut pos: usize = 0;
            while pos < input.len() {
                if pending_cr {
                    pending_cr = false;
                    if input.get(pos) == Some(&b'\n') {
                        pos += 1;
                    }
                    if remaining == 0 {
                        self.phase = StreamPhase::Csv;
                        break;
                    }
                }
                if remaining == 0 {
                    self.phase = StreamPhase::Csv;
                    break;
                }
                let Some(slice) = input.get(pos..) else {
                    break;
                };
                if let Some(rel) = slice.iter().position(|&b| b == b'\n' || b == b'\r') {
                    let newline_pos = pos + rel;
                    let byte = input.get(newline_pos).copied();
                    pos = newline_pos + 1;
                    remaining -= 1;
                    if byte == Some(b'\r') {
                        pending_cr = true;
                    } else if remaining == 0 {
                        self.phase = StreamPhase::Csv;
                        break;
                    }
                } else {
                    pos = input.len();
                    break;
                }
            }
            if matches!(self.phase, StreamPhase::SkipRows { .. }) {
                if remaining == 0 && !pending_cr {
                    self.phase = StreamPhase::Csv;
                } else {
                    self.phase = StreamPhase::SkipRows {
                        remaining,
                        pending_cr,
                    };
                }
            }
            input = input.get(pos..).unwrap_or(&[]);
        }

        if self.done || input.is_empty() || !matches!(self.phase, StreamPhase::Csv) {
            return Ok(());
        }

        self.feed_csv(input, limits)
    }

    fn feed_csv(&mut self, mut slice: &[u8], limits: &TenantLimits) -> wasmtime::Result<()> {
        let mut out_buf = [0u8; FIELD_SCRATCH_BYTES];
        while !slice.is_empty() && !self.done {
            let (result, bytes_read, bytes_written) = self.reader.read_field(slice, &mut out_buf);
            slice = slice.get(bytes_read..).unwrap_or(&[]);
            if bytes_written > 0
                && let Some(chunk) = out_buf.get(..bytes_written)
            {
                self.append_field_bytes(chunk, limits)?;
            }
            match result {
                ReadFieldResult::InputEmpty => break,
                ReadFieldResult::OutputFull => {}
                ReadFieldResult::Field { record_end } => {
                    self.finish_field(record_end, limits)?;
                }
                ReadFieldResult::End => {
                    self.done = true;
                    break;
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, limits: &TenantLimits) -> wasmtime::Result<()> {
        // Flush any partial non-BOM bytes (< 3 bytes total input).
        if let StreamPhase::Bom { buf, len } = self.phase {
            self.phase = self.post_bom_phase();
            if len > 0
                && !self.done
                && let Some(prefix) = buf.get(..len)
            {
                self.feed_after_bom(prefix, limits)?;
            }
        }

        if matches!(self.phase, StreamPhase::Csv) && !self.done {
            let mut out_buf = [0u8; FIELD_SCRATCH_BYTES];
            loop {
                let (result, _bytes_read, bytes_written) =
                    self.reader.read_field(&[], &mut out_buf);
                if bytes_written > 0
                    && let Some(chunk) = out_buf.get(..bytes_written)
                {
                    self.append_field_bytes(chunk, limits)?;
                }
                match result {
                    ReadFieldResult::InputEmpty | ReadFieldResult::End => {
                        self.done = true;
                        break;
                    }
                    ReadFieldResult::OutputFull => {}
                    ReadFieldResult::Field { record_end } => {
                        self.finish_field(record_end, limits)?;
                        if self.done {
                            break;
                        }
                    }
                }
            }
        }

        // If `columns` was requested on an empty / preamble-only input with no header row,
        // fail loud with TypeError naming the first missing column.
        if let ParseMode::Records {
            requested_columns: Some(requested),
            header_resolved: false,
            ..
        } = &self.mode
            && let Some(missing) = requested.first()
        {
            return Err(type_error(format!(
                "{}: column \"{}\" not found in header",
                self.op,
                truncated(missing)
            )));
        }

        Ok(())
    }

    fn retaining_current_field(&self) -> bool {
        match &self.mode {
            ParseMode::Rows => self.data_row_index >= self.offset,
            ParseMode::Records {
                header_resolved: false,
                ..
            } => true,
            ParseMode::Records {
                header_resolved: true,
                col_to_out_slot,
                col_index,
                ..
            } => {
                self.data_row_index >= self.offset
                    && col_to_out_slot.get(*col_index).copied().flatten().is_some()
            }
        }
    }

    fn in_flight_bytes(&self) -> usize {
        let row_slots = match &self.mode {
            ParseMode::Rows => 0,
            ParseMode::Records { row_slot_bytes, .. } => *row_slot_bytes,
        };
        self.retained_bytes
            .saturating_add(row_slots)
            .saturating_add(self.current_field.len())
    }

    fn append_field_bytes(&mut self, bytes: &[u8], limits: &TenantLimits) -> wasmtime::Result<()> {
        if !self.retaining_current_field() {
            return Ok(());
        }
        check_retained_budget(
            self.in_flight_bytes(),
            bytes.len(),
            self.max_retained,
            self.op,
        )?;
        let old_cap = self.current_field.capacity();
        let needed = self.current_field.len().saturating_add(bytes.len());
        if needed > old_cap {
            let delta = next_capacity_delta(old_cap, needed);
            self.scratch_memory.grow(limits, delta as u64)?;
            self.current_field
                .try_reserve(bytes.len())
                .map_err(fatal_host_error)?;
        }
        self.current_field.extend_from_slice(bytes);
        Ok(())
    }

    fn finish_field(&mut self, record_end: bool, limits: &TenantLimits) -> wasmtime::Result<()> {
        match &mut self.mode {
            ParseMode::Rows => {
                let retaining = self.data_row_index >= self.offset;
                if retaining {
                    let field_text = decode_utf8_borrowed(
                        &self.current_field,
                        &mut self.lossy_scratch,
                        &mut self.scratch_memory,
                        limits,
                        self.retained_bytes,
                        self.max_retained,
                        self.op,
                    )?;
                    self.current_chunk.push_field(
                        field_text,
                        limits,
                        &mut self.retained_bytes,
                        self.max_retained,
                        self.op,
                    )?;
                }
                self.current_field.clear();
                if record_end {
                    if retaining {
                        self.current_chunk.push_row_end(
                            limits,
                            &mut self.retained_bytes,
                            self.max_retained,
                            self.op,
                        )?;
                        self.total_rows += 1;
                        self.flush_chunk_if_full(limits)?;
                        if self.limit.is_some_and(|limit| self.total_rows >= limit) {
                            self.done = true;
                        }
                    }
                    self.data_row_index += 1;
                }
            }
            ParseMode::Records {
                header_resolved: false,
                ..
            } => {
                self.finish_header_field(record_end, limits)?;
            }
            ParseMode::Records {
                header_resolved: true,
                ..
            } => {
                self.finish_record_field(record_end, limits)?;
            }
        }
        Ok(())
    }

    fn finish_header_field(
        &mut self,
        record_end: bool,
        limits: &TenantLimits,
    ) -> wasmtime::Result<()> {
        let field_text = decode_utf8_borrowed(
            &self.current_field,
            &mut self.lossy_scratch,
            &mut self.scratch_memory,
            limits,
            self.retained_bytes,
            self.max_retained,
            self.op,
        )?;
        let header_delta = field_text
            .len()
            .saturating_add(std::mem::size_of::<String>());
        check_retained_budget(
            self.retained_bytes,
            header_delta,
            self.max_retained,
            self.op,
        )?;
        self.header_memory.grow(limits, header_delta as u64)?;
        let mut header = String::new();
        header
            .try_reserve_exact(field_text.len())
            .map_err(fatal_host_error)?;
        header.push_str(field_text);
        self.retained_bytes = self.retained_bytes.saturating_add(header_delta);
        self.current_field.clear();

        if let ParseMode::Records { raw_headers, .. } = &mut self.mode {
            raw_headers.try_reserve(1).map_err(fatal_host_error)?;
            raw_headers.push(header);
        }

        if record_end {
            self.resolve_headers(limits)?;
        }
        Ok(())
    }

    fn resolve_headers(&mut self, limits: &TenantLimits) -> wasmtime::Result<()> {
        let ParseMode::Records {
            requested_columns,
            requested_columns_memory,
            header_resolved,
            raw_headers,
            canonical_headers,
            col_to_out_slot,
            row_slots,
            row_slot_bytes,
            col_index,
        } = &mut self.mode
        else {
            return Ok(());
        };

        let raw = std::mem::take(raw_headers);
        let raw_len = raw.len();

        // Duplicate headers use last-column-wins.
        let mut last_index: BTreeMap<String, usize> = BTreeMap::new();
        for (idx, name) in raw.into_iter().enumerate() {
            last_index.insert(name, idx);
        }

        // Project requested columns if provided (fail-loud TypeError if missing);
        // otherwise keep every header in canonical sorted BTreeMap order.
        let selected: BTreeMap<String, usize> = match requested_columns.take() {
            Some(requested) => {
                let mut projected = BTreeMap::new();
                for name in requested {
                    let Some(&src_idx) = last_index.get(&name) else {
                        return Err(type_error(format!(
                            "{}: column \"{}\" not found in header",
                            self.op,
                            truncated(&name)
                        )));
                    };
                    projected.insert(name, src_idx);
                }
                projected
            }
            None => last_index,
        };
        *requested_columns_memory = None;

        let out_count = selected.len();
        let meta_bytes = raw_len
            .saturating_mul(std::mem::size_of::<Option<usize>>())
            .saturating_add(out_count.saturating_mul(std::mem::size_of::<Vec<u8>>()));
        self.scratch_memory.grow(limits, meta_bytes as u64)?;

        col_to_out_slot
            .try_reserve_exact(raw_len)
            .map_err(fatal_host_error)?;
        col_to_out_slot.resize(raw_len, None);

        canonical_headers
            .try_reserve_exact(out_count)
            .map_err(fatal_host_error)?;
        row_slots
            .try_reserve_exact(out_count)
            .map_err(fatal_host_error)?;

        for (out_slot, (name, src_idx)) in selected.into_iter().enumerate() {
            if let Some(slot_ref) = col_to_out_slot.get_mut(src_idx) {
                *slot_ref = Some(out_slot);
            }
            canonical_headers.push(name);
            row_slots.push(Vec::new());
        }

        *row_slot_bytes = 0;
        *col_index = 0;
        *header_resolved = true;

        if self.limit == Some(0) {
            self.done = true;
        }
        Ok(())
    }

    fn finish_record_field(
        &mut self,
        record_end: bool,
        limits: &TenantLimits,
    ) -> wasmtime::Result<()> {
        let retaining = self.data_row_index >= self.offset;
        if let ParseMode::Records {
            col_to_out_slot,
            row_slots,
            row_slot_bytes,
            col_index,
            ..
        } = &mut self.mode
        {
            if retaining
                && let Some(out_slot) = col_to_out_slot.get(*col_index).copied().flatten()
                && let Some(slot) = row_slots.get_mut(out_slot)
            {
                let field_len = self.current_field.len();
                let old_cap = slot.capacity();
                if field_len > old_cap {
                    let delta = next_capacity_delta(old_cap, field_len);
                    self.scratch_memory.grow(limits, delta as u64)?;
                    slot.try_reserve(field_len).map_err(fatal_host_error)?;
                }
                slot.clear();
                slot.extend_from_slice(&self.current_field);
                *row_slot_bytes = row_slot_bytes.saturating_add(field_len);
            }
            *col_index = col_index.saturating_add(1);
        }
        self.current_field.clear();

        if record_end {
            if retaining {
                if let ParseMode::Records {
                    row_slots,
                    row_slot_bytes,
                    ..
                } = &mut self.mode
                {
                    for slot in row_slots.iter_mut() {
                        let field_text = decode_utf8_borrowed(
                            slot,
                            &mut self.lossy_scratch,
                            &mut self.scratch_memory,
                            limits,
                            self.retained_bytes,
                            self.max_retained,
                            self.op,
                        )?;
                        self.current_chunk.push_field(
                            field_text,
                            limits,
                            &mut self.retained_bytes,
                            self.max_retained,
                            self.op,
                        )?;
                        slot.clear();
                    }
                    *row_slot_bytes = 0;
                }
                self.current_chunk.push_row_end(
                    limits,
                    &mut self.retained_bytes,
                    self.max_retained,
                    self.op,
                )?;
                self.total_rows += 1;
                self.flush_chunk_if_full(limits)?;
                if self.limit.is_some_and(|limit| self.total_rows >= limit) {
                    self.done = true;
                }
            }
            if let ParseMode::Records { col_index, .. } = &mut self.mode {
                *col_index = 0;
            }
            self.data_row_index += 1;
        }
        Ok(())
    }

    fn flush_chunk_if_full(&mut self, limits: &TenantLimits) -> wasmtime::Result<()> {
        if self.current_chunk.is_full() {
            let finished = std::mem::replace(&mut self.current_chunk, CsvChunk::new(limits)?);
            self.chunks.try_reserve(1).map_err(fatal_host_error)?;
            self.chunks.push(finished);
        }
        Ok(())
    }

    fn into_table(mut self) -> wasmtime::Result<CsvTable> {
        if !self.current_chunk.is_empty() {
            self.chunks.try_reserve(1).map_err(fatal_host_error)?;
            self.chunks.push(self.current_chunk);
        }
        let headers = match self.mode {
            ParseMode::Rows => Vec::new(),
            ParseMode::Records {
                canonical_headers, ..
            } => canonical_headers,
        };
        Ok(CsvTable {
            headers,
            chunks: self.chunks,
            total_rows: self.total_rows,
            _header_memory: Some(self.header_memory),
        })
    }
}

/// Decode `bytes` as UTF-8 without panicking on OOM. Valid UTF-8 borrows `bytes` directly
/// with zero allocation; invalid UTF-8 sequences are replaced with U+FFFD into `scratch`.
fn decode_utf8_borrowed<'a>(
    bytes: &'a [u8],
    scratch: &'a mut String,
    scratch_memory: &mut HostBytes,
    limits: &TenantLimits,
    retained_bytes: usize,
    max_retained: usize,
    op: &str,
) -> wasmtime::Result<&'a str> {
    if let Ok(valid) = std::str::from_utf8(bytes) {
        return Ok(valid);
    }
    scratch.clear();
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                append_lossy_str(
                    scratch,
                    valid,
                    scratch_memory,
                    limits,
                    retained_bytes,
                    max_retained,
                    op,
                )?;
                break;
            }
            Err(error) => {
                let valid_len = error.valid_up_to();
                if valid_len > 0
                    && let Some(valid_bytes) = rest.get(..valid_len)
                    && let Ok(valid) = std::str::from_utf8(valid_bytes)
                {
                    append_lossy_str(
                        scratch,
                        valid,
                        scratch_memory,
                        limits,
                        retained_bytes,
                        max_retained,
                        op,
                    )?;
                }
                append_lossy_str(
                    scratch,
                    "\u{FFFD}",
                    scratch_memory,
                    limits,
                    retained_bytes,
                    max_retained,
                    op,
                )?;
                let skip = valid_len.saturating_add(
                    error
                        .error_len()
                        .unwrap_or_else(|| rest.len().saturating_sub(valid_len)),
                );
                rest = rest.get(skip..).unwrap_or(&[]);
            }
        }
    }
    Ok(scratch.as_str())
}

fn append_lossy_str(
    scratch: &mut String,
    part: &str,
    scratch_memory: &mut HostBytes,
    limits: &TenantLimits,
    retained_bytes: usize,
    max_retained: usize,
    op: &str,
) -> wasmtime::Result<()> {
    check_retained_budget(
        retained_bytes.saturating_add(scratch.len()),
        part.len(),
        max_retained,
        op,
    )?;
    let old_cap = scratch.capacity();
    let needed = scratch.len().saturating_add(part.len());
    if needed > old_cap {
        let delta = next_capacity_delta(old_cap, needed);
        scratch_memory.grow(limits, delta as u64)?;
        scratch.try_reserve(part.len()).map_err(fatal_host_error)?;
    }
    scratch.push_str(part);
    Ok(())
}

// ---------------------------------------------------------------------------
// In-memory entry points (`parseRows`, `parseRecords`)
// ---------------------------------------------------------------------------

fn parse_rows_text(
    caller: &mut Caller<'_, StoreData>,
    text_val: &Val,
    options_val: &Val,
) -> wasmtime::Result<Val> {
    const OP: &str = "csv.parseRows";
    let options = read_parse_options(caller, options_val, OP)?;
    let text = read_string_arg(caller, text_val, OP)?;
    if options.limit == Some(0) {
        drop(text);
        return abi::new_array(caller, &[]);
    }
    let ceiling = retained_output_ceiling(caller.data().fs_max_read_size);
    let mut parser =
        CsvStreamParser::new_rows(OP, &options, ceiling, &caller.data().tenant_limits)?;
    feed_in_memory(caller, &mut parser, text.as_bytes())?;
    drop(text);
    let table = parser.into_table()?;
    marshal_rows(caller, table)
}

fn parse_records_text(
    caller: &mut Caller<'_, StoreData>,
    text_val: &Val,
    options_val: &Val,
) -> wasmtime::Result<Val> {
    const OP: &str = "csv.parseRecords";
    let options = read_record_options(caller, options_val, OP)?;
    let text = read_string_arg(caller, text_val, OP)?;
    let ceiling = retained_output_ceiling(caller.data().fs_max_read_size);
    let mut parser =
        CsvStreamParser::new_records(OP, options, ceiling, &caller.data().tenant_limits)?;
    feed_in_memory(caller, &mut parser, text.as_bytes())?;
    drop(text);
    let table = parser.into_table()?;
    marshal_records(caller, table)
}

fn feed_in_memory(
    caller: &mut Caller<'_, StoreData>,
    parser: &mut CsvStreamParser,
    bytes: &[u8],
) -> wasmtime::Result<()> {
    for slice in bytes.chunks(PARSE_SLICE_BYTES) {
        if parser.is_done() {
            break;
        }
        fuel::charge(&mut *caller, fuel::PARSE, slice.len() as u64)?;
        parser.feed(slice, &caller.data().tenant_limits)?;
    }
    if !parser.is_done() {
        parser.finish(&caller.data().tenant_limits)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// File-backed entry points (`readRows`, `readRecords`)
// ---------------------------------------------------------------------------

#[derive(serde::Serialize)]
struct ReadCsvRequest {
    path: String,
    delimiter: u8,
    skip_rows: usize,
    offset: usize,
    limit: Option<usize>,
    columns: Option<Vec<String>>,
}

async fn read_rows_file(
    caller: &mut Caller<'_, StoreData>,
    path_val: &Val,
    options_val: &Val,
) -> wasmtime::Result<Val> {
    const OP: &str = "csv.readRows";
    let path = read_string_arg(&mut *caller, path_val, OP)?;
    // Gate BEFORE validating options or touching disk so denied callers always
    // receive `PermissionDeniedError`.
    let ticket = check_and_approve_call(
        &mut *caller,
        "fs.read",
        serde_json::json!({ "path": &path }),
    )
    .await?;
    let options = read_parse_options(caller, options_val, OP)?;
    let request = ReadCsvRequest {
        path,
        delimiter: options.delimiter,
        skip_rows: options.skip_rows,
        offset: options.offset,
        limit: options.limit,
        columns: None,
    };
    let table = runtime_effects::execute(caller, OP, request, move |caller, effect_id, request| {
        Box::pin(
            async move { stream_csv_file(caller, &effect_id, ticket, OP, request, false).await },
        )
    })
    .await?;
    marshal_rows(caller, table)
}

async fn read_records_file(
    caller: &mut Caller<'_, StoreData>,
    path_val: &Val,
    options_val: &Val,
) -> wasmtime::Result<Val> {
    const OP: &str = "csv.readRecords";
    let path = read_string_arg(&mut *caller, path_val, OP)?;
    // Gate BEFORE validating options or touching disk so denied callers always
    // receive `PermissionDeniedError`.
    let ticket = check_and_approve_call(
        &mut *caller,
        "fs.read",
        serde_json::json!({ "path": &path }),
    )
    .await?;
    let options = read_record_options(caller, options_val, OP)?;
    let request = ReadCsvRequest {
        path,
        delimiter: options.parse.delimiter,
        skip_rows: options.parse.skip_rows,
        offset: options.parse.offset,
        limit: options.parse.limit,
        columns: options.columns,
    };
    let table = runtime_effects::execute(caller, OP, request, move |caller, effect_id, request| {
        Box::pin(
            async move { stream_csv_file(caller, &effect_id, ticket, OP, request, true).await },
        )
    })
    .await?;
    marshal_records(caller, table)
}

async fn stream_csv_file(
    caller: &mut Caller<'_, StoreData>,
    effect_id: &crate::runtime::durable::EffectId,
    ticket: Option<crate::runtime::decision::CallTicket>,
    op: &'static str,
    request: ReadCsvRequest,
    as_records: bool,
) -> wasmtime::Result<CsvTable> {
    charge_path_work(caller, &request.path)?;
    let filesystem = caller.data().filesystem.clone();
    let work = begin_work(caller)?;
    let meta = filesystem
        .metadata(effect_id, Some(work.clone()), &request.path, true)
        .await
        .map_err(|e| backend_error(op, &request.path, e))?;
    if meta.is_dir() {
        work.settle(&mut *caller)?;
        wasmtime::bail!("{op} {}: path is a directory", request.path);
    }
    if !meta.is_file() {
        work.settle(&mut *caller)?;
        wasmtime::bail!("{op} {}: path is not a regular file", request.path);
    }

    let parse_opts = ParseOptions {
        delimiter: request.delimiter,
        skip_rows: request.skip_rows,
        offset: request.offset,
        limit: request.limit,
    };
    if !as_records && parse_opts.limit == Some(0) {
        work.settle(&mut *caller)?;
        record_payload(&*caller, ticket, Side::Response, || {
            Payload::meta(serde_json::json!({ "rows": 0, "bytes": 0 })).with_size(0)
        });
        return Ok(CsvTable::empty());
    }

    let ceiling = retained_output_ceiling(caller.data().fs_max_read_size);
    let mut parser = if as_records {
        let rec_opts = RecordOptions {
            parse: parse_opts,
            columns: request.columns,
            columns_memory: None,
        };
        CsvStreamParser::new_records(op, rec_opts, ceiling, &caller.data().tenant_limits)?
    } else {
        CsvStreamParser::new_rows(op, &parse_opts, ceiling, &caller.data().tenant_limits)?
    };

    let mut file_offset: u64 = 0;
    let file_len = meta.len();
    loop {
        if parser.is_done() {
            break;
        }
        // Bound raw bytes below the parser: charge SYSCALL + IO before each chunk read,
        // inside `effects::execute` so durable replay never double-charges I/O fuel.
        let expected = file_len
            .saturating_sub(file_offset)
            .clamp(1, READ_CHUNK_BYTES);
        fuel::charge(&mut *caller, fuel::SYSCALL, 1)?;
        fuel::charge(&mut *caller, fuel::IO, expected)?;
        let chunk = filesystem
            .read(
                effect_id,
                Some(work.clone()),
                &request.path,
                file_offset,
                READ_CHUNK_BYTES,
            )
            .await
            .map_err(|e| backend_error(op, &request.path, e))?;
        if chunk.is_empty() {
            break;
        }
        let chunk_len = chunk.len() as u64;
        if chunk_len > expected {
            fuel::charge(&mut *caller, fuel::IO, chunk_len - expected)?;
        }
        // Charge PARSE on chunk bytes inside `effects::execute` as well.
        fuel::charge(&mut *caller, fuel::PARSE, chunk_len)?;
        file_offset = file_offset.saturating_add(chunk_len);
        parser.feed(&chunk, &caller.data().tenant_limits)?;
        if chunk_len < READ_CHUNK_BYTES {
            break;
        }
    }

    if !parser.is_done() {
        parser.finish(&caller.data().tenant_limits)?;
    }

    work.settle(&mut *caller)?;
    let table = parser.into_table()?;
    record_payload(&*caller, ticket, Side::Response, || {
        Payload::meta(serde_json::json!({
            "rows": table.total_rows,
            "bytes": file_offset,
        }))
        .with_size(file_offset)
    });
    Ok(table)
}

fn charge_path_work(caller: &mut Caller<'_, StoreData>, path: &str) -> wasmtime::Result<()> {
    let path_cost = caller.data().filesystem.path_cost(path);
    fuel::charge(&mut *caller, fuel::SYSCALL, 1)?;
    fuel::charge_host_fuel(&mut *caller, path_cost)
}

fn begin_work(caller: &mut Caller<'_, StoreData>) -> wasmtime::Result<Arc<fuel::WorkBudget>> {
    Ok(Arc::new(fuel::WorkBudget::new(fuel::remaining_fuel(
        caller,
    )?)))
}

// ---------------------------------------------------------------------------
// WasmGC marshalling (shared immutable header `$string`s + chunked drop)
// ---------------------------------------------------------------------------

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

/// Hoisted WasmGC string handles + reusable UTF-16 scratch buffer so marshalling
/// tens of thousands of cells avoids per-cell `Vec<u16>` heap allocations, `Arc`
/// clones, and vtable lookups.
struct StringMarshaler {
    code_units_pre: Arc<ArrayRefPre>,
    string_pre: Arc<StructRefPre>,
    string_vtable: Val,
    empty_str: Val,
    utf16_scratch: Vec<u16>,
    scratch_memory: HostBytes,
}

impl StringMarshaler {
    fn new(caller: &mut Caller<'_, StoreData>) -> wasmtime::Result<Self> {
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
        Ok(Self {
            code_units_pre,
            string_pre,
            string_vtable,
            empty_str,
            utf16_scratch: Vec::new(),
            scratch_memory,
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
        Ok(Val::AnyRef(Some(st.to_anyref())))
    }
}

fn marshal_rows(caller: &mut Caller<'_, StoreData>, table: CsvTable) -> wasmtime::Result<Val> {
    let total_rows = table.total_rows;
    if total_rows == 0 {
        return abi::new_array(caller, &[]);
    }

    let total_rows_u32 = crate::runtime::array_storage::checked_length(total_rows)?;
    let (array_pre, raw_array_pre) = {
        let abi = caller
            .data()
            .host_abi
            .as_ref()
            .ok_or_else(|| fatal_host_error("host_abi unset (prelude not instantiated)"))?;
        (Arc::clone(&abi.array_pre), Arc::clone(&abi.raw_array_pre))
    };
    let array_vtable = host_array_vtable(caller)?;
    let mut strings = StringMarshaler::new(caller)?;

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
            let field_end = read_u32_le(&chunk.row_ends_le, r)?;
            if field_end < prev_row_end {
                return Err(fatal_host_error("csv chunk row offsets are not monotonic"));
            }
            let row_len = field_end - prev_row_end;
            let row_len_u32 = crate::runtime::array_storage::checked_length(row_len)?;
            cell_vals.clear();
            if row_len > cell_vals.capacity() {
                let delta = row_len
                    .saturating_sub(cell_vals.capacity())
                    .saturating_mul(std::mem::size_of::<Val>());
                cell_memory.grow(&caller.data().tenant_limits, delta as u64)?;
                cell_vals.try_reserve(row_len).map_err(fatal_host_error)?;
            }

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
            out_idx = out_idx
                .checked_add(1)
                .ok_or_else(|| fatal_host_error("csv row index overflow"))?;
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

fn marshal_records(caller: &mut Caller<'_, StoreData>, table: CsvTable) -> wasmtime::Result<Val> {
    let total_rows = table.total_rows;
    if total_rows == 0 {
        return abi::new_array(caller, &[]);
    }

    let total_rows_u32 = crate::runtime::array_storage::checked_length(total_rows)?;
    let col_count = table.headers.len();

    let (array_pre, raw_array_pre) = {
        let abi = caller
            .data()
            .host_abi
            .as_ref()
            .ok_or_else(|| fatal_host_error("host_abi unset (prelude not instantiated)"))?;
        (Arc::clone(&abi.array_pre), Arc::clone(&abi.raw_array_pre))
    };
    let array_vtable = host_array_vtable(caller)?;
    let mut strings = StringMarshaler::new(caller)?;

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
            out_idx = out_idx
                .checked_add(1)
                .ok_or_else(|| fatal_host_error("csv record index overflow"))?;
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

// ---------------------------------------------------------------------------
// Serialization (`stringify`)
// ---------------------------------------------------------------------------

enum BoundedWriteFailure {
    LimitExceeded,
    Allocation(std::collections::TryReserveError),
}

struct BoundedVecWriter {
    buf: Vec<u8>,
    max_bytes: usize,
    failure: Option<BoundedWriteFailure>,
}

impl BoundedVecWriter {
    fn new(max_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_bytes,
            failure: None,
        }
    }
}

impl Write for BoundedVecWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let next_len = self.buf.len().checked_add(data.len());
        if next_len.is_none_or(|n| n > self.max_bytes) {
            self.failure = Some(BoundedWriteFailure::LimitExceeded);
            return Err(io::Error::other("csv stringify output limit exceeded"));
        }
        if let Err(err) = self.buf.try_reserve(data.len()) {
            self.failure = Some(BoundedWriteFailure::Allocation(err));
            return Err(io::Error::other("csv stringify allocation failed"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn stringify_rows(
    caller: &mut Caller<'_, StoreData>,
    rows_val: &Val,
    options_val: &Val,
) -> wasmtime::Result<Val> {
    const OP: &str = "csv.stringify";
    let options = read_stringify_options(caller, options_val, OP)?;
    let intr = intrinsic_types(&mut *caller)?;
    if !is_a(caller, rows_val, &intr.array)? {
        return Err(type_error(format!(
            "{OP}: rows must be an array of string arrays"
        )));
    }

    let outer = ArrayStorage::read(caller, rows_val)?;
    if outer.len == 0 {
        let empty = write_submilli_string_struct(caller, "")?;
        return Ok(Val::AnyRef(Some(empty.to_anyref())));
    }

    let ceiling = stringify_output_ceiling(caller.data().fs_max_read_size);
    let mut writer = csv::WriterBuilder::new()
        .delimiter(options.delimiter)
        .terminator(options.line_ending)
        .flexible(true)
        .from_writer(BoundedVecWriter::new(ceiling));

    let mut out_memory = HostBytes::new(&caller.data().tenant_limits, 0)?;
    let mut charged_out_cap: usize = 0;

    let mut row_fields: Vec<String> = Vec::new();
    let mut row_scratch_memory = HostBytes::new(&caller.data().tenant_limits, 0)?;
    let mut row_scratch_cap: usize = 0;

    for row_idx in 0..outer.len {
        fuel::charge(&mut *caller, fuel::ELEM, 1)?;
        let row_val = outer.backing.get(&mut *caller, row_idx)?;
        if !is_a(caller, &row_val, &intr.array)? {
            return Err(type_error(format!(
                "{OP}: row {row_idx} must be an array of strings"
            )));
        }
        let inner = ArrayStorage::read(caller, &row_val)?;
        let cell_count = inner.len as usize;

        row_fields.clear();
        if cell_count > row_fields.capacity() {
            let need = cell_count.saturating_sub(row_fields.capacity());
            let delta = need.saturating_mul(std::mem::size_of::<String>());
            row_scratch_memory.grow(&caller.data().tenant_limits, delta as u64)?;
            row_fields
                .try_reserve(cell_count)
                .map_err(fatal_host_error)?;
        }

        let mut row_text_bytes: usize = 0;
        for col_idx in 0..inner.len {
            fuel::charge(&mut *caller, fuel::ELEM, 1)?;
            let cell_val = inner.backing.get(&mut *caller, col_idx)?;
            if !is_a(caller, &cell_val, &intr.string)? {
                return Err(type_error(format!(
                    "{OP}: cell [{row_idx}][{col_idx}] must be a string"
                )));
            }
            let units = string_code_unit_len(caller, &cell_val, OP)?;
            if row_text_bytes.saturating_add(units) > ceiling {
                return Err(range_error(format!(
                    "{OP}: output exceeds limit of {ceiling} bytes"
                )));
            }
            let cell = read_string_arg(caller, &cell_val, OP)?;
            row_text_bytes = row_text_bytes
                .checked_add(cell.len())
                .filter(|&n| n <= ceiling)
                .ok_or_else(|| {
                    range_error(format!("{OP}: output exceeds limit of {ceiling} bytes"))
                })?;
            if row_text_bytes > row_scratch_cap {
                row_scratch_memory.grow(
                    &caller.data().tenant_limits,
                    (row_text_bytes - row_scratch_cap) as u64,
                )?;
                row_scratch_cap = row_text_bytes;
            }
            row_fields.push(cell);
        }

        let min_out_len = writer.get_ref().buf.len().saturating_add(row_text_bytes);
        if min_out_len > charged_out_cap {
            out_memory.grow(
                &caller.data().tenant_limits,
                (min_out_len - charged_out_cap) as u64,
            )?;
            charged_out_cap = min_out_len;
        }

        fuel::charge(&mut *caller, fuel::PARSE, row_text_bytes as u64)?;
        let write_result = writer.write_record(&row_fields);
        if let Err(err) = write_result {
            return Err(map_writer_error(writer, err, ceiling, OP));
        }

        let current_cap = writer.get_ref().buf.capacity();
        if current_cap > charged_out_cap {
            out_memory.grow(
                &caller.data().tenant_limits,
                (current_cap - charged_out_cap) as u64,
            )?;
            charged_out_cap = current_cap;
        }
    }

    drop(row_fields);
    drop(row_scratch_memory);

    if let Err(err) = writer.flush() {
        return Err(map_writer_error(writer, err.into(), ceiling, OP));
    }

    let inner = writer
        .into_inner()
        .map_err(|err| fatal_host_error(format!("{OP}: flush failed: {err}")))?;
    let current_cap = inner.buf.capacity();
    if current_cap > charged_out_cap {
        out_memory.grow(
            &caller.data().tenant_limits,
            (current_cap - charged_out_cap) as u64,
        )?;
    }

    let text = std::str::from_utf8(&inner.buf)
        .map_err(|_| fatal_host_error("csv.stringify produced non-UTF-8 bytes"))?;
    let out = write_submilli_string_struct(caller, text)?;
    drop(inner);
    drop(out_memory);
    Ok(Val::AnyRef(Some(out.to_anyref())))
}

fn map_writer_error(
    writer: csv::Writer<BoundedVecWriter>,
    err: csv::Error,
    ceiling: usize,
    op: &str,
) -> wasmtime::Error {
    match writer.get_ref().failure.as_ref() {
        Some(BoundedWriteFailure::LimitExceeded) => {
            range_error(format!("{op}: output exceeds limit of {ceiling} bytes"))
        }
        Some(BoundedWriteFailure::Allocation(alloc_err)) => {
            fatal_host_error(format!("{op}: allocation failed: {alloc_err}"))
        }
        None => fatal_host_error(format!("{op}: write failed: {err}")),
    }
}
