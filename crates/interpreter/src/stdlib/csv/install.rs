//! Explicit host registrations for `submilli:csv`.

use wasmtime::{FuncType, HeapType, Linker, RefType, ValType};

use crate::runtime::StoreData;
use crate::runtime::host::{abi_arg, abi_result, register_host_fn, register_host_value_async};
use crate::runtime::intrinsic_types::build_intrinsic_types;

use super::{
    MODULE_NAME, parse_records_text, parse_rows_text, read_records_file, read_rows_file,
    stringify_rows,
};

pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = build_intrinsic_types(&engine)?;
    let string = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.string.clone()),
    ));
    let array = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.array.clone()),
    ));
    let nullable_object = ValType::Ref(RefType::new(true, HeapType::ConcreteStruct(intr.object)));

    let csv_fn = |name: &str| crate::mangle::package_symbol(MODULE_NAME, name);

    register_host_fn(
        linker,
        MODULE_NAME,
        csv_fn("parseRows"),
        FuncType::new(
            &engine,
            [string.clone(), nullable_object.clone()],
            [array.clone()],
        ),
        |caller, params, results| {
            let text_val = *abi_arg(params, 0)?;
            let options_val = *abi_arg(params, 1)?;
            *abi_result(results, 0)? = parse_rows_text(caller, &text_val, &options_val)?;
            Ok(())
        },
    )?;

    register_host_fn(
        linker,
        MODULE_NAME,
        csv_fn("parseRecords"),
        FuncType::new(
            &engine,
            [string.clone(), nullable_object.clone()],
            [array.clone()],
        ),
        |caller, params, results| {
            let text_val = *abi_arg(params, 0)?;
            let options_val = *abi_arg(params, 1)?;
            *abi_result(results, 0)? = parse_records_text(caller, &text_val, &options_val)?;
            Ok(())
        },
    )?;

    register_host_value_async(
        linker,
        MODULE_NAME,
        csv_fn("readRows"),
        FuncType::new(
            &engine,
            [string.clone(), nullable_object.clone()],
            [array.clone()],
        ),
        |caller, params| {
            Box::pin(async move {
                let path_val = *abi_arg(params, 0)?;
                let options_val = *abi_arg(params, 1)?;
                read_rows_file(caller, &path_val, &options_val).await
            })
        },
    )?;

    register_host_value_async(
        linker,
        MODULE_NAME,
        csv_fn("readRecords"),
        FuncType::new(
            &engine,
            [string.clone(), nullable_object.clone()],
            [array.clone()],
        ),
        |caller, params| {
            Box::pin(async move {
                let path_val = *abi_arg(params, 0)?;
                let options_val = *abi_arg(params, 1)?;
                read_records_file(caller, &path_val, &options_val).await
            })
        },
    )?;

    register_host_fn(
        linker,
        MODULE_NAME,
        csv_fn("stringify"),
        FuncType::new(&engine, [array, nullable_object], [string]),
        |caller, params, results| {
            let rows_val = *abi_arg(params, 0)?;
            let options_val = *abi_arg(params, 1)?;
            *abi_result(results, 0)? = stringify_rows(caller, &rows_val, &options_val)?;
            Ok(())
        },
    )?;

    Ok(())
}
