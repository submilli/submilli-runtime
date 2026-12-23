//! Unified streaming RFC 4180 CSV parser (`csv_core::Reader`) and compact
//! chunked table representation (`CsvTable` / `CsvChunk`) for durable replay.

use csv_core::ReadFieldResult;
use wasmtime::Caller;

use crate::runtime::StoreData;
use crate::runtime::effects as runtime_effects;
use crate::runtime::fuel;
use crate::runtime::host::{fatal_host_error, range_error, type_error};
use crate::runtime::limits::{HostBytes, TenantLimits};
use crate::stdlib::shared::truncated;

use super::options::{ParseOptions, RecordOptions};
use super::{MAX_COLUMNS_OPTION, next_capacity_delta, reserve_tracked_string, reserve_tracked_vec};

/// Stack scratch buffer size for `csv_core::Reader::read_field`.
const FIELD_SCRATCH_BYTES: usize = 16 * 1024;

/// Soft thresholds for splitting retained rows into `CsvChunk`s so marshalling drops
/// native buffers incrementally as WasmGC values are allocated.
const CHUNK_MAX_ROWS: usize = 2_048;
const CHUNK_MAX_DATA_BYTES: usize = 256 * 1024;

/// UTF-8 Byte Order Mark (`\u{FEFF}`).
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

// ---------------------------------------------------------------------------
// Compact chunked table representation (serializable for durable replay)
// ---------------------------------------------------------------------------

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CsvChunk {
    /// Concatenated UTF-8 field text for all rows in this chunk.
    pub(super) data: String,
    /// Little-endian `u32` byte-end offsets into `data`, one per retained field.
    #[serde(with = "runtime_effects::binary")]
    pub(super) field_ends_le: Vec<u8>,
    /// Little-endian `u32` field-end counts into `field_ends_le`, one per retained row.
    #[serde(with = "runtime_effects::binary")]
    pub(super) row_ends_le: Vec<u8>,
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

    pub(super) fn row_count(&self) -> usize {
        self.row_ends_le.len() / 4
    }

    pub(super) fn field_count(&self) -> usize {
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

        if let Some(mem) = self.memory.as_mut() {
            reserve_tracked_vec(&mut self.row_ends_le, 4, mem, limits)?;
        } else {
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

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct CsvTable {
    /// Sorted canonical header names for `*Records`; empty for `*Rows`.
    pub(super) headers: Vec<String>,
    /// Chunked row data; consumed and dropped chunk-by-chunk during marshalling.
    pub(super) chunks: Vec<CsvChunk>,
    pub(super) total_rows: usize,
    #[serde(skip)]
    pub(super) _header_memory: Option<HostBytes>,
}

// ---------------------------------------------------------------------------
// Unified streaming parser (`csv_core::Reader` with `Terminator::CRLF`)
// ---------------------------------------------------------------------------

enum StreamPhase {
    Bom { buf: [u8; 3], len: usize },
    SkipRows { remaining: usize, pending_cr: bool },
    Csv,
}

struct RecordBodyState {
    canonical_headers: Vec<String>,
    col_to_out_slot: Vec<Option<usize>>,
    row_slots: Vec<Vec<u8>>,
    row_slot_bytes: usize,
    col_index: usize,
}

enum ParseMode {
    Rows,
    RecordsHeader {
        requested_columns: Option<Vec<String>>,
        requested_columns_memory: Option<HostBytes>,
        raw_headers: Vec<String>,
    },
    RecordsBody(RecordBodyState),
}

pub(super) struct CsvStreamParser {
    op: &'static str,
    phase: StreamPhase,
    /// Tracks whether `csv_core::Reader` has received its first byte.
    ///
    /// `csv-core 0.1.13` unconditionally strips a leading UTF-8 BOM on its first
    /// `read_field` call when `input.len() >= 3`. Because we already handle BOM
    /// stripping explicitly in `StreamPhase::Bom`, feeding the first CSV byte
    /// alone flips `csv_core`'s internal `has_read` flag without triggering its
    /// built-in BOM stripping (preventing both double-stripping and silent
    /// truncation when `\uFEFF` lands on a slice boundary after `skipRows`).
    reader_started: bool,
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
    pub(super) fn new_rows(
        op: &'static str,
        options: &ParseOptions,
        max_retained: usize,
        limits: &TenantLimits,
    ) -> wasmtime::Result<Self> {
        Self::new(
            op,
            options,
            ParseMode::Rows,
            options.limit == Some(0),
            max_retained,
            limits,
        )
    }

    pub(super) fn new_records(
        op: &'static str,
        options: RecordOptions,
        max_retained: usize,
        limits: &TenantLimits,
    ) -> wasmtime::Result<Self> {
        let mode = ParseMode::RecordsHeader {
            requested_columns: options.columns,
            requested_columns_memory: options.columns_memory,
            raw_headers: Vec::new(),
        };
        Self::new(op, &options.parse, mode, false, max_retained, limits)
    }

    fn new(
        op: &'static str,
        parse: &ParseOptions,
        mode: ParseMode,
        done: bool,
        max_retained: usize,
        limits: &TenantLimits,
    ) -> wasmtime::Result<Self> {
        let reader = csv_core::ReaderBuilder::new()
            .delimiter(parse.delimiter)
            .terminator(csv_core::Terminator::CRLF)
            .build();
        Ok(Self {
            op,
            phase: StreamPhase::Bom {
                buf: [0; 3],
                len: 0,
            },
            reader_started: false,
            skip_rows: parse.skip_rows,
            offset: parse.offset,
            limit: parse.limit,
            reader,
            mode,
            data_row_index: 0,
            total_rows: 0,
            done,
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

    pub(super) fn is_done(&self) -> bool {
        self.done
    }

    pub(super) fn feed(
        &mut self,
        caller: &mut Caller<'_, StoreData>,
        mut input: &[u8],
    ) -> wasmtime::Result<()> {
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
                        self.phase = self.post_bom_phase();
                        break;
                    }
                } else {
                    self.phase = self.post_bom_phase();
                    if len > 0
                        && let Some(prefix) = buf.get(..len)
                    {
                        self.feed_after_bom(caller, prefix)?;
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
            self.feed_after_bom(caller, input)?;
        }
        Ok(())
    }

    pub(super) fn finish(&mut self, caller: &mut Caller<'_, StoreData>) -> wasmtime::Result<()> {
        // Flush any partial non-BOM bytes (< 3 bytes total input).
        if let StreamPhase::Bom { buf, len } = self.phase {
            self.phase = self.post_bom_phase();
            if len > 0
                && !self.done
                && let Some(prefix) = buf.get(..len)
            {
                self.feed_after_bom(caller, prefix)?;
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
                    self.append_field_bytes(chunk, &caller.data().tenant_limits)?;
                }
                match result {
                    ReadFieldResult::InputEmpty | ReadFieldResult::End => {
                        self.done = true;
                        break;
                    }
                    ReadFieldResult::OutputFull => {}
                    ReadFieldResult::Field { record_end } => {
                        self.finish_field(caller, record_end)?;
                        if self.done {
                            break;
                        }
                    }
                }
            }
        }

        // If `columns` was requested on an empty / preamble-only input with no header row,
        // fail loud with TypeError naming the first missing column.
        if let ParseMode::RecordsHeader {
            requested_columns: Some(requested),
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

    pub(super) fn into_table(mut self) -> wasmtime::Result<CsvTable> {
        if !self.current_chunk.is_empty() {
            self.chunks.try_reserve(1).map_err(fatal_host_error)?;
            self.chunks.push(self.current_chunk);
        }
        let headers = match self.mode {
            ParseMode::Rows | ParseMode::RecordsHeader { .. } => Vec::new(),
            ParseMode::RecordsBody(body) => body.canonical_headers,
        };
        Ok(CsvTable {
            headers,
            chunks: self.chunks,
            total_rows: self.total_rows,
            _header_memory: Some(self.header_memory),
        })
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

    fn feed_after_bom(
        &mut self,
        caller: &mut Caller<'_, StoreData>,
        mut input: &[u8],
    ) -> wasmtime::Result<()> {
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
                }
                if remaining == 0 {
                    break;
                }
                let Some(slice) = input.get(pos..) else {
                    break;
                };
                if let Some(rel) = slice.iter().position(|&b| b == b'\n' || b == b'\r') {
                    let newline_pos = pos + rel;
                    let is_cr = input.get(newline_pos) == Some(&b'\r');
                    pos = newline_pos + 1;
                    remaining -= 1;
                    pending_cr = is_cr;
                } else {
                    pos = input.len();
                    break;
                }
            }
            self.phase = if remaining == 0 && !pending_cr {
                StreamPhase::Csv
            } else {
                StreamPhase::SkipRows {
                    remaining,
                    pending_cr,
                }
            };
            input = input.get(pos..).unwrap_or(&[]);
        }

        if self.done || input.is_empty() || !matches!(self.phase, StreamPhase::Csv) {
            return Ok(());
        }

        self.feed_csv(caller, input)
    }

    fn feed_csv(
        &mut self,
        caller: &mut Caller<'_, StoreData>,
        mut slice: &[u8],
    ) -> wasmtime::Result<()> {
        let mut out_buf = [0u8; FIELD_SCRATCH_BYTES];
        if !self.reader_started {
            self.reader_started = true;
            if let Some((first_byte, rest)) = slice.split_at_checked(1) {
                self.feed_csv_slice(caller, first_byte, &mut out_buf)?;
                slice = rest;
            }
        }
        if !slice.is_empty() && !self.done {
            self.feed_csv_slice(caller, slice, &mut out_buf)?;
        }
        Ok(())
    }

    fn feed_csv_slice(
        &mut self,
        caller: &mut Caller<'_, StoreData>,
        mut slice: &[u8],
        out_buf: &mut [u8; FIELD_SCRATCH_BYTES],
    ) -> wasmtime::Result<()> {
        while !slice.is_empty() && !self.done {
            let (result, bytes_read, bytes_written) = self.reader.read_field(slice, out_buf);
            slice = slice.get(bytes_read..).unwrap_or(&[]);
            if bytes_written > 0
                && let Some(chunk) = out_buf.get(..bytes_written)
            {
                self.append_field_bytes(chunk, &caller.data().tenant_limits)?;
            }
            match result {
                ReadFieldResult::InputEmpty => break,
                ReadFieldResult::OutputFull => {}
                ReadFieldResult::Field { record_end } => {
                    self.finish_field(caller, record_end)?;
                }
                ReadFieldResult::End => {
                    self.done = true;
                    break;
                }
            }
        }
        Ok(())
    }

    fn retaining_current_field(&self) -> bool {
        match &self.mode {
            ParseMode::Rows => self.data_row_index >= self.offset,
            ParseMode::RecordsHeader { .. } => true,
            ParseMode::RecordsBody(body) => {
                self.data_row_index >= self.offset
                    && body
                        .col_to_out_slot
                        .get(body.col_index)
                        .copied()
                        .flatten()
                        .is_some()
            }
        }
    }

    fn in_flight_bytes(&self) -> usize {
        let row_slots = match &self.mode {
            ParseMode::Rows | ParseMode::RecordsHeader { .. } => 0,
            ParseMode::RecordsBody(body) => body.row_slot_bytes,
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
        reserve_tracked_vec(
            &mut self.current_field,
            bytes.len(),
            &mut self.scratch_memory,
            limits,
        )?;
        self.current_field.extend_from_slice(bytes);
        Ok(())
    }

    fn finish_field(
        &mut self,
        caller: &mut Caller<'_, StoreData>,
        record_end: bool,
    ) -> wasmtime::Result<()> {
        match &mut self.mode {
            ParseMode::Rows => {
                let limits = &caller.data().tenant_limits;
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
                        self.commit_retained_row(limits)?;
                    }
                    self.data_row_index += 1;
                }
            }
            ParseMode::RecordsHeader { .. } => {
                self.finish_header_field(caller, record_end)?;
            }
            ParseMode::RecordsBody(_) => {
                self.finish_record_field(&caller.data().tenant_limits, record_end)?;
            }
        }
        Ok(())
    }

    fn finish_header_field(
        &mut self,
        caller: &mut Caller<'_, StoreData>,
        record_end: bool,
    ) -> wasmtime::Result<()> {
        let limits = &caller.data().tenant_limits;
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
        self.header_memory.grow(limits, field_text.len() as u64)?;
        let mut header = String::new();
        header
            .try_reserve_exact(field_text.len())
            .map_err(fatal_host_error)?;
        header.push_str(field_text);
        self.retained_bytes = self.retained_bytes.saturating_add(header_delta);
        self.current_field.clear();

        if let ParseMode::RecordsHeader { raw_headers, .. } = &mut self.mode {
            if raw_headers.len() >= MAX_COLUMNS_OPTION {
                return Err(range_error(format!(
                    "{}: header exceeds maximum of {MAX_COLUMNS_OPTION} columns",
                    self.op
                )));
            }
            reserve_tracked_vec(raw_headers, 1, &mut self.header_memory, limits)?;
            raw_headers.push(header);
        }

        if record_end {
            self.resolve_headers(caller)?;
        }
        Ok(())
    }

    fn resolve_headers(&mut self, caller: &mut Caller<'_, StoreData>) -> wasmtime::Result<()> {
        let ParseMode::RecordsHeader {
            requested_columns,
            requested_columns_memory,
            raw_headers,
        } = &mut self.mode
        else {
            return Ok(());
        };

        let raw = std::mem::take(raw_headers);
        let requested = requested_columns.take();
        let _requested_mem = requested_columns_memory.take();
        let raw_len = raw.len();

        fuel::charge_host_fuel(&mut *caller, fuel::sort_cost(raw_len as u64))?;
        let limits = &caller.data().tenant_limits;

        // Track and sort `(header_name, src_idx)` in a fallibly reserved Vec instead of a
        // BTreeMap so every allocation is admitted against `TenantLimits`.
        let mut indexed: Vec<(String, usize)> = Vec::new();
        let indexed_bytes = raw_len.saturating_mul(std::mem::size_of::<(String, usize)>());
        let _indexed_mem = HostBytes::new(limits, indexed_bytes as u64)?;
        indexed
            .try_reserve_exact(raw_len)
            .map_err(fatal_host_error)?;
        for (idx, name) in raw.into_iter().enumerate() {
            indexed.push((name, idx));
        }
        indexed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        // Deduplicate in-place using last-column-wins (highest `src_idx` per name).
        let _dedup_mem = HostBytes::new(
            limits,
            (indexed
                .len()
                .saturating_mul(std::mem::size_of::<(String, usize)>())) as u64,
        )?;
        let mut deduped: Vec<(String, usize)> = Vec::new();
        deduped
            .try_reserve_exact(indexed.len())
            .map_err(fatal_host_error)?;
        for entry in indexed {
            if let Some(last) = deduped.last_mut()
                && last.0 == entry.0
            {
                *last = entry;
            } else {
                deduped.push(entry);
            }
        }

        // Project requested columns (fail-loud TypeError if missing); otherwise keep every
        // deduplicated header in canonical sorted order.
        let selected: Vec<(String, usize)> = match requested {
            Some(requested) => {
                fuel::charge_host_fuel(&mut *caller, fuel::sort_cost(requested.len() as u64))?;
                let limits = &caller.data().tenant_limits;
                let mut projected: Vec<(String, usize)> = Vec::new();
                let proj_bytes = requested
                    .len()
                    .saturating_mul(std::mem::size_of::<(String, usize)>());
                let _proj_mem = HostBytes::new(limits, proj_bytes as u64)?;
                projected
                    .try_reserve_exact(requested.len())
                    .map_err(fatal_host_error)?;
                for name in requested {
                    let Ok(pos) = deduped.binary_search_by(|(h, _)| h.as_str().cmp(name.as_str()))
                    else {
                        return Err(type_error(format!(
                            "{}: column \"{}\" not found in header",
                            self.op,
                            truncated(&name)
                        )));
                    };
                    let Some((_, src_idx)) = deduped.get(pos) else {
                        return Err(fatal_host_error("csv header lookup out of bounds"));
                    };
                    projected.push((name, *src_idx));
                }
                projected.sort_by(|a, b| a.0.cmp(&b.0));
                projected.dedup_by(|a, b| a.0 == b.0);
                projected
            }
            None => deduped,
        };

        let limits = &caller.data().tenant_limits;
        let out_count = selected.len();
        let meta_bytes = raw_len
            .saturating_mul(std::mem::size_of::<Option<usize>>())
            .saturating_add(out_count.saturating_mul(std::mem::size_of::<Vec<u8>>()));
        self.scratch_memory.grow(limits, meta_bytes as u64)?;

        let mut col_to_out_slot = Vec::new();
        col_to_out_slot
            .try_reserve_exact(raw_len)
            .map_err(fatal_host_error)?;
        col_to_out_slot.resize(raw_len, None);

        let mut canonical_headers = Vec::new();
        canonical_headers
            .try_reserve_exact(out_count)
            .map_err(fatal_host_error)?;
        let mut row_slots = Vec::new();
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

        self.mode = ParseMode::RecordsBody(RecordBodyState {
            canonical_headers,
            col_to_out_slot,
            row_slots,
            row_slot_bytes: 0,
            col_index: 0,
        });

        if self.limit == Some(0) {
            self.done = true;
        }
        Ok(())
    }

    fn finish_record_field(
        &mut self,
        limits: &TenantLimits,
        record_end: bool,
    ) -> wasmtime::Result<()> {
        let retaining = self.data_row_index >= self.offset;
        if let ParseMode::RecordsBody(body) = &mut self.mode {
            if retaining
                && let Some(out_slot) = body.col_to_out_slot.get(body.col_index).copied().flatten()
                && let Some(slot) = body.row_slots.get_mut(out_slot)
            {
                let field_len = self.current_field.len();
                slot.clear();
                reserve_tracked_vec(slot, field_len, &mut self.scratch_memory, limits)?;
                slot.extend_from_slice(&self.current_field);
                body.row_slot_bytes = body.row_slot_bytes.saturating_add(field_len);
            }
            body.col_index = body.col_index.saturating_add(1);
        }
        self.current_field.clear();

        if record_end {
            if retaining {
                if let ParseMode::RecordsBody(body) = &mut self.mode {
                    for slot in &mut body.row_slots {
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
                    body.row_slot_bytes = 0;
                }
                self.commit_retained_row(limits)?;
            }
            if let ParseMode::RecordsBody(body) = &mut self.mode {
                body.col_index = 0;
            }
            self.data_row_index += 1;
        }
        Ok(())
    }

    fn commit_retained_row(&mut self, limits: &TenantLimits) -> wasmtime::Result<()> {
        self.current_chunk.push_row_end(
            limits,
            &mut self.retained_bytes,
            self.max_retained,
            self.op,
        )?;
        self.total_rows += 1;
        if self.current_chunk.is_full() {
            let finished = std::mem::replace(&mut self.current_chunk, CsvChunk::new(limits)?);
            reserve_tracked_vec(&mut self.chunks, 1, &mut self.scratch_memory, limits)?;
            self.chunks.push(finished);
        }
        if self.limit.is_some_and(|limit| self.total_rows >= limit) {
            self.done = true;
        }
        Ok(())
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
    reserve_tracked_string(scratch, part.len(), scratch_memory, limits)?;
    scratch.push_str(part);
    Ok(())
}
