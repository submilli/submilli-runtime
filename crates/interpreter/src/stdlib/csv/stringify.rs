//! RFC 4180 CSV serialization (`stringify`) using `csv::WriterBuilder` with
//! cumulative output ceilings and pre-allocation `HostBytes` admission.

use std::cell::Cell;
use std::io::{self, Write};

use wasmtime::{Caller, Val};

use crate::runtime::StoreData;
use crate::runtime::array_storage::ArrayStorage;
use crate::runtime::fuel;
use crate::runtime::host::{
    fatal_host_error, range_error, read_string_arg, string_code_unit_len, type_error,
    write_submilli_string_struct,
};
use crate::runtime::intrinsic_types::intrinsic_types;
use crate::runtime::limits::HostBytes;
use crate::runtime::prelude::collection::is_a;

use super::options::read_stringify_options;
use super::{next_capacity_delta, reserve_tracked_vec, stringify_output_ceiling};

pub(super) fn stringify_rows(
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
    let mut written_bytes: usize = 0;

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
        reserve_tracked_vec(
            &mut row_fields,
            cell_count,
            &mut row_scratch_memory,
            &caller.data().tenant_limits,
        )?;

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
            if written_bytes
                .saturating_add(row_text_bytes)
                .saturating_add(units)
                > ceiling
            {
                return Err(range_error(format!(
                    "{OP}: output exceeds limit of {ceiling} bytes"
                )));
            }
            let cell = read_string_arg(caller, &cell_val, OP)?;
            row_text_bytes = row_text_bytes
                .checked_add(cell.len())
                .filter(|&n| written_bytes.saturating_add(n) <= ceiling)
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

        // Compute the exact RFC 4180 byte length for this row (including quote doubling
        // and terminators) BEFORE admitting HostBytes or writing, so exceeding `ceiling`
        // always surfaces as a catchable `RangeError` and tight `TenantLimits` rejects
        // BEFORE `BoundedVecWriter` allocates.
        let encoded_len = encoded_row_bytes(&row_fields, options.delimiter, options.line_ending);
        let next_written = written_bytes
            .checked_add(encoded_len)
            .filter(|&n| n <= ceiling)
            .ok_or_else(|| range_error(format!("{OP}: output exceeds limit of {ceiling} bytes")))?;

        if next_written > charged_out_cap {
            let growth = next_capacity_delta(charged_out_cap, next_written)
                .min(ceiling.saturating_sub(charged_out_cap));
            out_memory.grow(&caller.data().tenant_limits, growth as u64)?;
            charged_out_cap = charged_out_cap.saturating_add(growth);
            writer.get_ref().set_admitted_cap(charged_out_cap);
        }

        fuel::charge(&mut *caller, fuel::PARSE, row_text_bytes as u64)?;
        if let Err(err) = writer.write_record(&row_fields) {
            return Err(map_writer_error(writer, err, ceiling, OP));
        }
        written_bytes = next_written;

        let current_cap = writer.get_ref().buf.capacity();
        if current_cap > charged_out_cap {
            out_memory.grow(
                &caller.data().tenant_limits,
                (current_cap - charged_out_cap) as u64,
            )?;
            charged_out_cap = current_cap;
            writer.get_ref().set_admitted_cap(charged_out_cap);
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

/// Exact encoded byte length `csv::Writer` (with `QuoteStyle::Necessary` and
/// `flexible(true)`) emits for `fields`.
fn encoded_row_bytes(fields: &[String], delimiter: u8, terminator: csv::Terminator) -> usize {
    let term_len = match terminator {
        csv::Terminator::CRLF => 2,
        csv::Terminator::Any(_) => 1,
        _ => 1,
    };
    if fields.is_empty() {
        return 2usize.saturating_add(term_len);
    }
    if fields.len() == 1 && fields.first().is_some_and(String::is_empty) {
        return 2usize.saturating_add(term_len);
    }
    let mut total = fields.len().saturating_sub(1).saturating_add(term_len);
    for field in fields {
        let mut needs_quotes = false;
        let mut quote_count: usize = 0;
        for &b in field.as_bytes() {
            if b == b'"' {
                needs_quotes = true;
                quote_count = quote_count.saturating_add(1);
            } else if b == delimiter || b == b'\n' || b == b'\r' {
                needs_quotes = true;
            }
        }
        total = total.saturating_add(field.len());
        if needs_quotes {
            total = total.saturating_add(2).saturating_add(quote_count);
        }
    }
    total
}

enum BoundedWriteFailure {
    LimitExceeded,
    Allocation(std::collections::TryReserveError),
}

struct BoundedVecWriter {
    buf: Vec<u8>,
    max_bytes: usize,
    admitted_cap: Cell<usize>,
    failure: Option<BoundedWriteFailure>,
}

impl BoundedVecWriter {
    fn new(max_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_bytes,
            admitted_cap: Cell::new(0),
            failure: None,
        }
    }

    fn set_admitted_cap(&self, cap: usize) {
        self.admitted_cap.set(cap);
    }
}

impl Write for BoundedVecWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let Some(next_len) = self.buf.len().checked_add(data.len()) else {
            self.failure = Some(BoundedWriteFailure::LimitExceeded);
            return Err(io::Error::other("csv stringify output limit exceeded"));
        };
        if next_len > self.max_bytes {
            self.failure = Some(BoundedWriteFailure::LimitExceeded);
            return Err(io::Error::other("csv stringify output limit exceeded"));
        }
        let old_cap = self.buf.capacity();
        if next_len > old_cap {
            let cap_limit = self.admitted_cap.get().min(self.max_bytes);
            let target_cap = old_cap
                .saturating_add(next_capacity_delta(old_cap, next_len))
                .min(cap_limit)
                .max(next_len);
            let extra = target_cap.saturating_sub(self.buf.len());
            if let Err(err) = self.buf.try_reserve_exact(extra) {
                self.failure = Some(BoundedWriteFailure::Allocation(err));
                return Err(io::Error::other("csv stringify allocation failed"));
            }
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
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
