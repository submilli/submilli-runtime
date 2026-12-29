//! Option parsing and validation for `submilli:csv`.

use wasmtime::{Caller, Val};

use crate::runtime::StoreData;
use crate::runtime::array_storage::ArrayStorage;
use crate::runtime::fuel;
use crate::runtime::host::{
    fatal_host_error, range_error, read_boxed_number, read_string_arg, string_code_unit_len,
    type_error,
};
use crate::runtime::intrinsic_types::intrinsic_types;
use crate::runtime::limits::HostBytes;
use crate::runtime::prelude::collection::is_a;
use crate::runtime::prelude::object;
use crate::runtime::prelude::undefined::is_undefined;
use crate::stdlib::http::present_field;

use super::{MAX_COLUMNS_OPTION, retained_output_ceiling};

/// Maximum safe integer representable losslessly in JS `number` (`2^53 - 1`).
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

#[derive(Clone, Debug)]
pub(super) struct ParseOptions {
    pub(super) delimiter: u8,
    pub(super) skip_rows: usize,
    pub(super) offset: usize,
    pub(super) limit: Option<usize>,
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
pub(super) struct RecordOptions {
    pub(super) parse: ParseOptions,
    pub(super) columns: Option<Vec<String>>,
    pub(super) columns_memory: Option<HostBytes>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct StringifyOptions {
    pub(super) delimiter: u8,
    pub(super) line_ending: csv::Terminator,
}

impl Default for StringifyOptions {
    fn default() -> Self {
        Self {
            delimiter: b',',
            line_ending: csv::Terminator::Any(b'\n'),
        }
    }
}

pub(super) fn read_parse_options(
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

pub(super) fn read_record_options(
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

pub(super) fn read_stringify_options(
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
