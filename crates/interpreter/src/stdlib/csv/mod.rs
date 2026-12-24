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
mod marshal;
mod options;
mod parser;
mod stringify;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use wasmtime::{Caller, Val};

use crate::runtime::StoreData;
use crate::runtime::call_log::{Payload, Side, record_payload};
use crate::runtime::effects as runtime_effects;
use crate::runtime::fuel;
use crate::runtime::host::{fatal_host_error, read_string_arg, string_code_unit_len};
use crate::runtime::limits::{HostBytes, TenantLimits};
use crate::stdlib::abi;
use crate::stdlib::fs::backend_error;
use crate::stdlib::shared::check_and_approve_call;

use marshal::{marshal_records, marshal_rows};
use options::{ParseOptions, RecordOptions, read_parse_options, read_record_options};
use parser::{CsvStreamParser, CsvTable};
use stringify::stringify_rows;

pub const MODULE_NAME: &str = "submilli:csv";

pub use declaration::package_declaration;
pub use install::install;

/// Hard ceiling on retained CSV output bytes, safely below `effects::MAX_OUTCOME_BYTES` (64 MiB).
const MAX_RETAINED_OUTPUT_BYTES: u64 = 48 * 1024 * 1024;

/// Maximum UTF-16 code units a string built by `stringify` may produce (matches prelude string cap).
const MAX_STRINGIFY_BYTES: u64 = 32 * 1024 * 1024;

/// Maximum entries accepted in `options.columns` and maximum header columns in `*Records`.
const MAX_COLUMNS_OPTION: usize = 16_384;

/// Stateless VFS read chunk size for `readRows` / `readRecords`.
const READ_CHUNK_BYTES: u64 = 256 * 1024;

/// In-memory parse slice size so `parse*` stops charging `PARSE` fuel early when `limit` hits.
const PARSE_SLICE_BYTES: usize = 64 * 1024;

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
    if options.limit == Some(0) {
        let _ = string_code_unit_len(caller, text_val, OP)?;
        return abi::new_array(caller, &[]);
    }
    let text = read_string_arg(caller, text_val, OP)?;
    let text_memory = HostBytes::new(&caller.data().tenant_limits, text.len() as u64)?;
    let ceiling = retained_output_ceiling(caller.data().fs_max_read_size);
    let mut parser =
        CsvStreamParser::new_rows(OP, &options, ceiling, &caller.data().tenant_limits)?;
    feed_in_memory(caller, &mut parser, text.as_bytes())?;
    drop(text);
    drop(text_memory);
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
    let text_memory = HostBytes::new(&caller.data().tenant_limits, text.len() as u64)?;
    let ceiling = retained_output_ceiling(caller.data().fs_max_read_size);
    let mut parser =
        CsvStreamParser::new_records(OP, options, ceiling, &caller.data().tenant_limits)?;
    feed_in_memory(caller, &mut parser, text.as_bytes())?;
    drop(text);
    drop(text_memory);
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
        parser.feed(caller, slice)?;
    }
    if !parser.is_done() {
        parser.finish(caller)?;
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

enum CsvReadMode {
    Rows(ParseOptions),
    Records(RecordOptions),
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
    let mode = CsvReadMode::Rows(options);
    let table = runtime_effects::execute(caller, OP, request, move |caller, effect_id, request| {
        Box::pin(async move {
            stream_csv_file(caller, &effect_id, ticket, OP, &request.path, mode).await
        })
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
    let RecordOptions {
        parse,
        columns,
        columns_memory,
    } = read_record_options(caller, options_val, OP)?;
    let request = ReadCsvRequest {
        path,
        delimiter: parse.delimiter,
        skip_rows: parse.skip_rows,
        offset: parse.offset,
        limit: parse.limit,
        columns,
    };
    let table = runtime_effects::execute(caller, OP, request, move |caller, effect_id, request| {
        Box::pin(async move {
            let mode = CsvReadMode::Records(RecordOptions {
                parse,
                columns: request.columns,
                columns_memory,
            });
            stream_csv_file(caller, &effect_id, ticket, OP, &request.path, mode).await
        })
    })
    .await?;
    marshal_records(caller, table)
}

async fn stream_csv_file(
    caller: &mut Caller<'_, StoreData>,
    effect_id: &crate::runtime::durable::EffectId,
    ticket: Option<crate::runtime::decision::CallTicket>,
    op: &'static str,
    path: &str,
    mode: CsvReadMode,
) -> wasmtime::Result<CsvTable> {
    let work = begin_work(caller)?;
    let result = stream_csv_file_body(caller, effect_id, ticket, op, path, mode, &work).await;
    let settle_result = work.settle(&mut *caller);
    match (result, settle_result) {
        (Ok(table), Ok(())) => Ok(table),
        (Err(err), _) => Err(err),
        (Ok(_), Err(err)) => Err(err),
    }
}

async fn stream_csv_file_body(
    caller: &mut Caller<'_, StoreData>,
    effect_id: &crate::runtime::durable::EffectId,
    ticket: Option<crate::runtime::decision::CallTicket>,
    op: &'static str,
    path: &str,
    mode: CsvReadMode,
    work: &Arc<fuel::WorkBudget>,
) -> wasmtime::Result<CsvTable> {
    charge_path_work(caller, path)?;
    let filesystem = caller.data().filesystem.clone();
    let meta = filesystem
        .metadata(effect_id, Some(work.clone()), path, true)
        .await
        .map_err(|e| backend_error(op, path, e))?;
    if meta.is_dir() {
        wasmtime::bail!("{op} {path}: path is a directory");
    }
    if !meta.is_file() {
        wasmtime::bail!("{op} {path}: path is not a regular file");
    }

    let ceiling = retained_output_ceiling(caller.data().fs_max_read_size);
    let mut parser = match mode {
        CsvReadMode::Rows(opts) => {
            CsvStreamParser::new_rows(op, &opts, ceiling, &caller.data().tenant_limits)?
        }
        CsvReadMode::Records(opts) => {
            CsvStreamParser::new_records(op, opts, ceiling, &caller.data().tenant_limits)?
        }
    };

    let mut file_offset: u64 = 0;
    let file_len = meta.len();
    loop {
        if parser.is_done() {
            break;
        }
        // Bound raw bytes below the parser: charge path resolution + SYSCALL + IO before
        // each stateless 256 KiB read, inside `effects::execute` so durable replay never
        // double-charges I/O or parse fuel.
        let expected = file_len
            .saturating_sub(file_offset)
            .clamp(1, READ_CHUNK_BYTES);
        charge_path_work(caller, path)?;
        fuel::charge(&mut *caller, fuel::IO, expected)?;
        let chunk = filesystem
            .read(
                effect_id,
                Some(work.clone()),
                path,
                file_offset,
                READ_CHUNK_BYTES,
            )
            .await
            .map_err(|e| backend_error(op, path, e))?;
        if chunk.is_empty() {
            break;
        }
        let chunk_len = chunk.len() as u64;
        if chunk_len > expected {
            fuel::charge(&mut *caller, fuel::IO, chunk_len - expected)?;
        }
        fuel::charge(&mut *caller, fuel::PARSE, chunk_len)?;
        file_offset = file_offset.saturating_add(chunk_len);
        parser.feed(caller, &chunk)?;
        if chunk_len < READ_CHUNK_BYTES {
            break;
        }
    }

    if !parser.is_done() {
        parser.finish(caller)?;
    }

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
// Shared memory & ceiling helpers
// ---------------------------------------------------------------------------

fn retained_output_ceiling(fs_max_read_size: u64) -> usize {
    let capped = fs_max_read_size.min(MAX_RETAINED_OUTPUT_BYTES);
    usize::try_from(capped).unwrap_or(usize::MAX)
}

fn stringify_output_ceiling(fs_max_read_size: u64) -> usize {
    let capped = fs_max_read_size.min(MAX_STRINGIFY_BYTES);
    usize::try_from(capped).unwrap_or(usize::MAX)
}

/// Conservative estimate of additional bytes/elements a `Vec`/`String` `try_reserve` will allocate.
fn next_capacity_delta(old_cap: usize, min_needed: usize) -> usize {
    let doubled = old_cap.saturating_mul(2).max(64);
    let target = doubled.max(min_needed);
    target.saturating_sub(old_cap)
}

/// Admit capacity growth against `TenantLimits` before reserving additional elements in `vec`.
fn reserve_tracked_vec<T>(
    vec: &mut Vec<T>,
    additional: usize,
    memory: &mut HostBytes,
    limits: &TenantLimits,
) -> wasmtime::Result<()> {
    let old_cap = vec.capacity();
    let needed = vec.len().saturating_add(additional);
    if needed > old_cap {
        let delta_elems = next_capacity_delta(old_cap, needed);
        let delta_bytes = delta_elems.saturating_mul(std::mem::size_of::<T>());
        memory.grow(limits, delta_bytes as u64)?;
        vec.try_reserve(additional).map_err(fatal_host_error)?;
    }
    Ok(())
}

/// Admit capacity growth against `TenantLimits` before reserving additional bytes in `string`.
fn reserve_tracked_string(
    string: &mut String,
    additional: usize,
    memory: &mut HostBytes,
    limits: &TenantLimits,
) -> wasmtime::Result<()> {
    let old_cap = string.capacity();
    let needed = string.len().saturating_add(additional);
    if needed > old_cap {
        let delta_bytes = next_capacity_delta(old_cap, needed);
        memory.grow(limits, delta_bytes as u64)?;
        string.try_reserve(additional).map_err(fatal_host_error)?;
    }
    Ok(())
}
