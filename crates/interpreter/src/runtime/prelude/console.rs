//! The `Console` interface, the `console` global, and its `log`.
//!
//! TypeScript's lib declares `Console` as an interface only, so it stays one
//! here: no program can `new` it or test it with `instanceof`, and an
//! interface may extend it or an object implement it. The `console` global
//! is a real object, the one instance of a host class built at install
//! ([`crate::runtime::host_class`]), not named by any declaration. Its `log`
//! is a closure in the instance, as a class's method is, so a call or a read
//! of `console.log` finds it by name as for any object implementing the
//! interface, and `const log = console.log` reads the method as a value.
//!
//! `log` renders each value through its vtable `toString` slot; the pieces
//! are space-joined and written to the store's console stream with a
//! trailing newline.

use std::io::Write;

use wasmtime::{Caller, HeapType, Linker, RefType, Store, Val, ValType};

use crate::runtime::StoreData;
use crate::runtime::fuel;
use crate::runtime::host::{abi_arg, abi_result, fatal_host_error, register_host_fn_async};
use crate::runtime::host_class::{self, HostClass, HostClassSpec, SlotDecl};
use crate::runtime::intrinsic_types::{IntrinsicTypes, build_intrinsic_types};
use crate::runtime::prelude::MODULE_NAME;
use crate::runtime::prelude::vtable::{dispatch_vtable_slot, read_string_units};
use crate::{MangledName, Param, Type};

/// The vtable slots, in vtable order.
const SLOTS: [SlotDecl; 1] = [SlotDecl::new("log", 1).with_parameters(r#"[{"r":true}]"#)];

/// The dispatch key of `Console#<member>`.
fn key(member: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("Console"), member)
}

pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = build_intrinsic_types(&engine)?;
    register_host_fn_async(
        linker,
        MODULE_NAME,
        key("log"),
        host_class::slot_type(&engine, &intr, &SLOTS, "log")?,
        |caller, params, results| {
            Box::pin(async move {
                log(caller, abi_arg(params, 1)?).await?;
                *abi_result(results, 0)? = crate::runtime::prelude::undefined::value(caller)?;
                Ok(())
            })
        },
    )?;
    Ok(())
}

/// Write the values of the rest array `rest`, as `console.log` does.
async fn log(caller: &mut Caller<'_, StoreData>, rest: &Val) -> wasmtime::Result<()> {
    let mut units = Vec::new();
    let mut first = true;
    for elem in super::array::read_array(caller, rest, "console.log")? {
        if !first {
            units.push(u16::from(b' '));
        }
        first = false;
        units.extend(to_string_units(caller, &elem).await?);
    }
    // toString hooks may have effects; a fuel stop here must not discard them.
    fuel::settle(&mut *caller, fuel::SCAN, units.len() as u64)?;
    let mut line = String::from_utf16_lossy(&units);
    line.push('\n');
    let mut output = CountedWriter {
        sink: &mut caller.data_mut().console,
        written: 0,
    };
    let result = output.write_all(line.as_bytes());
    let written = output.written;
    fuel::settle(&mut *caller, fuel::IO, written)?;
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::FileTooLarge => {
            Err(crate::runtime::host::range_error(error.to_string()))
        }
        Err(error) => Err(fatal_host_error(error)),
    }
}

/// Build the class of `console` against this store's slot funcs, define its
/// vtable global and the `console` global holding its instance, and return
/// the class. Runs after [`install`] registered the funcs on `linker`.
pub(crate) fn install_class(
    linker: &mut Linker<StoreData>,
    store: &mut Store<StoreData>,
    intr: &IntrinsicTypes,
    string_vtable: Val,
    closure_vtable: Val,
) -> wasmtime::Result<HostClass> {
    let universal = crate::runtime::prelude::vtable::tagged_object_universal_slots(
        store,
        intr,
        "[object console]",
    );
    let class = HostClass::install(
        linker,
        store,
        intr,
        string_vtable,
        HostClassSpec {
            key: &crate::mangle::prelude("Console"),
            internal_slots: &[],
            slots: &SLOTS,
            universal,
        },
    )?;
    let console = class.new_instance_at_install(store, closure_vtable)?;
    // Typed as codegen imports a prelude value of an interface type: a
    // mutable `(ref null $Object)`.
    let global = wasmtime::Global::new(
        &mut *store,
        wasmtime::GlobalType::new(
            ValType::Ref(RefType::new(
                true,
                HeapType::ConcreteStruct(intr.object.clone()),
            )),
            wasmtime::Mutability::Var,
        ),
        Val::AnyRef(Some(console.to_anyref())),
    )?;
    linker.define(
        &mut *store,
        MODULE_NAME,
        crate::mangle::prelude("console").as_str(),
        global,
    )?;
    Ok(class)
}

/// Whether `value` is the `console` object.
pub(crate) fn is_console(
    caller: &mut Caller<'_, StoreData>,
    value: &Val,
) -> wasmtime::Result<bool> {
    let class = caller
        .data()
        .host_abi
        .as_ref()
        .map(|abi| abi.console_class.clone())
        .ok_or_else(|| fatal_host_error("console: prelude is not installed"))?;
    class.is_exact(caller, value)
}

struct CountedWriter<'a> {
    sink: &'a mut Box<dyn Write + Send>,
    written: u64,
}

impl Write for CountedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.sink.write(bytes)?;
        self.written = self.written.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.sink.flush()
    }
}

/// A logged value's display units: its vtable `toString` slot's result.
async fn to_string_units(
    caller: &mut Caller<'_, StoreData>,
    val: &Val,
) -> wasmtime::Result<Vec<u16>> {
    match val {
        Val::AnyRef(Some(_)) => {
            let s = dispatch_vtable_slot(caller, val, 0, &[]).await?;
            read_string_units(caller, &s, "console.log")
        }
        // `console.log` takes `unknown`, so a nullable value holding `null` reaches here.
        // It has no vtable to dispatch through; it prints as `null`, as in JavaScript.
        Val::AnyRef(None) => Ok("null".encode_utf16().collect()),
        other => Err(wasmtime::Error::msg(format!(
            "console.log: null/invalid value {other:?}"
        ))),
    }
}

/// The type surface this module implements: its slice of the prelude
/// declaration (see `declaration::prelude_package_declaration`).
pub(crate) fn declare_types(defs: &mut crate::PackageDeclaration) {
    use crate::runtime::prelude::declaration::doc;
    use crate::{Dispatch, MethodSig, Span, TypeKind, TypeSymbol, ValueKind, ValueSymbol};
    use std::collections::BTreeMap;
    defs.types.insert(
        "Console".to_string(),
        TypeSymbol {
            name: "Console".to_string(),
            mangled_name: crate::mangle::prelude("Console"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Interface {
                extends: Vec::new(),
                index: None,
                more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::from([(
                    "log".to_string(),
                    MethodSig {
                        overloads: Vec::new(),
                        optional: false,
                        generics: Default::default(),
                        params: vec![Param::rest("rest", Type::Array(Box::new(Type::Unknown)))],
                        ret: Type::Void,
                        predicate: None,
                        doc: doc(
                            "/**\n * Writes values to the console output, separated by spaces and followed by a newline.\n * @param args Values to write; each is coerced as in template interpolation.\n */",
                        ),
                        private_name: false,
                        abstract_member: false,
                        inherited_from: None,
                        reads_this: false,
                    },
                )]),
                properties: BTreeMap::new(),
                call: None,
                construct: None,
                dispatch: Dispatch::VTable,
                doc: doc("/** Diagnostic console — `console.log` writes to stdout. */"),
            },
            type_only: false,
        },
    );

    defs.values.insert(
        "console".to_string(),
        ValueSymbol {
            name: "console".to_string(),
            mangled_name: crate::mangle::prelude("console"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: Type::prelude_interface("Console".to_string(), Vec::new()),
                doc: doc("/** The global console used for diagnostic output. */"),
            },
            type_only: false,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host's slot table follows the interface the guest calls through.
    #[test]
    fn slots_follow_the_declaration() {
        let mut defs = crate::PackageDeclaration::with_package(MODULE_NAME);
        declare_types(&mut defs);
        host_class::assert_slots_follow(&defs.types["Console"].kind, &SLOTS);
    }
}
