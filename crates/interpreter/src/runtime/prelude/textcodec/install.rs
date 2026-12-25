//! ABI wiring for the `TextEncoder` and `TextDecoder` classes: their
//! declarations, the host fns behind their constructors and vtable slots, and
//! the store-bound classes themselves (vtable, field names, closures; see
//! [`crate::runtime::host_class`]). Neither class has state, so an instance
//! holds no internal slot, and the methods ignore the receiver. As for
//! `RegExp`, the `TextEncoder` value is a `TextEncoderConstructor`, whose
//! construct signature makes an instance as the class's constructor does.

use crate::runtime::host::{abi_arg, abi_result};
use wasmtime::{FuncType, HeapType, Linker, RefType, Store, Val, ValType};

use crate::runtime::StoreData;
use crate::runtime::fuel;
use crate::runtime::host::{
    read_string_arg, read_uint8_array_arg, register_host_fn, write_submilli_string_struct,
    write_submilli_uint8array_struct,
};
use crate::runtime::host_class::{self, HostClass, HostClassSpec, SlotDecl};
use crate::runtime::intrinsic_types::{IntrinsicTypes, build_intrinsic_types, intrinsic_types};
use crate::runtime::prelude::{MODULE_NAME, declare_method};
use crate::{MangledName, PackageDeclaration, Type};

/// `TextEncoder`'s vtable slots, in vtable order.
const ENCODER_SLOTS: [SlotDecl; 1] = [SlotDecl::new("encode", 1).returns_uint8_array()];

/// `TextDecoder`'s vtable slots, in vtable order.
const DECODER_SLOTS: [SlotDecl; 1] = [SlotDecl::new("decode", 1).returns_string()];

/// One of the two classes.
#[derive(Clone, Copy)]
pub(crate) enum Codec {
    Encoder,
    Decoder,
}

impl Codec {
    const ALL: [Self; 2] = [Self::Encoder, Self::Decoder];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Encoder => "TextEncoder",
            Self::Decoder => "TextDecoder",
        }
    }

    /// The vtable slots, in vtable order.
    fn slots(self) -> &'static [SlotDecl] {
        match self {
            Self::Encoder => &ENCODER_SLOTS,
            Self::Decoder => &DECODER_SLOTS,
        }
    }

    /// What `String` of an instance gives, as in JavaScript.
    fn tag(self) -> &'static str {
        match self {
            Self::Encoder => "[object TextEncoder]",
            Self::Decoder => "[object TextDecoder]",
        }
    }

    /// The doc of the construct signature of the class's value.
    fn construct_doc(self) -> &'static str {
        match self {
            Self::Encoder => {
                "/** Construct a new `TextEncoder` instance. v1 takes no options (UTF-8 only). */"
            }
            Self::Decoder => {
                "/** Construct a new `TextDecoder` instance. v1 takes no options (UTF-8 only; throws on invalid bytes). */"
            }
        }
    }

    /// The class's declaration.
    fn declaration(self) -> crate::TypeKind {
        match self {
            Self::Encoder => class_kind(
                "encode",
                method(
                    vec![crate::Param::new("s", Type::String)],
                    Type::Uint8Array,
                    "/**\n * UTF-8 encode `s` into a `Uint8Array`. Strings are UTF-16 internally; each Unicode code point becomes one to four UTF-8 bytes.\n * @param s The string to encode.\n */",
                ),
                "/** Encodes UTF-16 strings to UTF-8 byte arrays. Mirrors the WHATWG Encoding Standard `TextEncoder`. Construct one with `new TextEncoder()`. */",
            ),
            Self::Decoder => class_kind(
                "decode",
                method(
                    vec![crate::Param::new("bytes", Type::Uint8Array)],
                    Type::String,
                    "/**\n * Decode `bytes` as UTF-8 into a UTF-16 string. Throws a catchable `TypeError` on invalid UTF-8.\n * @param bytes The bytes to decode.\n */",
                ),
                "/** Decodes UTF-8 byte arrays into UTF-16 strings. Mirrors the WHATWG Encoding Standard `TextDecoder`. UTF-8 only in v1: `new TextDecoder()` takes no `encoding` or options. */",
            ),
        }
    }

    /// The class of this store.
    fn class(self, caller: &wasmtime::Caller<'_, StoreData>) -> wasmtime::Result<HostClass> {
        let abi =
            caller.data().host_abi.as_ref().ok_or_else(|| {
                crate::runtime::host::fatal_host_error("prelude is not installed")
            })?;
        Ok(match self {
            Self::Encoder => abi.text_encoder_class.clone(),
            Self::Decoder => abi.text_decoder_class.clone(),
        })
    }
}

/// The dispatch key of `<class>#<member>`.
fn key(class: &str, member: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude(class), member)
}

pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = build_intrinsic_types(&engine)?;
    let this = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));

    register_host_fn(
        linker,
        MODULE_NAME,
        key("TextEncoder", "encode"),
        host_class::slot_type(&engine, &intr, &ENCODER_SLOTS, "encode")?,
        |caller, params, results| {
            // A typed call passes a string; a call through a looser
            // structural view may not.
            let string = intrinsic_types(&mut *caller)?.string.clone();
            if !crate::runtime::prelude::collection::is_a(caller, abi_arg(params, 1)?, &string)? {
                return Err(crate::runtime::host::type_error(
                    "TextEncoder#encode: expected a string",
                ));
            }
            let s = read_string_arg(caller, abi_arg(params, 1)?, "TextEncoder#encode")?;
            let st = write_submilli_uint8array_struct(caller, s.as_bytes())?;
            *abi_result(results, 0)? = Val::AnyRef(Some(st.to_anyref()));
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        MODULE_NAME,
        key("TextDecoder", "decode"),
        host_class::slot_type(&engine, &intr, &DECODER_SLOTS, "decode")?,
        |caller, params, results| {
            let bytes = read_uint8_array_arg(caller, abi_arg(params, 1)?, "TextDecoder#decode")?;
            fuel::charge(&mut *caller, fuel::SCAN, bytes.len() as u64)?;
            let s = std::str::from_utf8(&bytes).map_err(|e| {
                crate::runtime::host::type_error(format!(
                    "TextDecoder.decode: invalid UTF-8 at byte {}: {e}",
                    e.valid_up_to(),
                ))
            })?;
            let st = write_submilli_string_struct(caller, s)?;
            *abi_result(results, 0)? = Val::AnyRef(Some(st.to_anyref()));
            Ok(())
        },
    )?;
    for codec in Codec::ALL {
        let name = codec.name();
        let instance = ValType::Ref(RefType::new(
            false,
            host_class::instance_type(&engine, &intr, codec.slots())?.into(),
        ));
        // `new TextEncoder()`: the class's constructor, and the construct
        // signature of the `TextEncoder` value.
        for constructor in [key(name, "constructor"), construct_key(name)] {
            register_host_fn(
                linker,
                MODULE_NAME,
                constructor,
                FuncType::new(&engine, [], [instance.clone()]),
                move |caller, _params, results| {
                    let instance = codec.class(caller)?.new_instance(caller, &[])?;
                    *abi_result(results, 0)? = Val::AnyRef(Some(instance.to_anyref()));
                    Ok(())
                },
            )?;
        }
        // `super()` of a subclass: the instance its constructor made has
        // nothing left to set up.
        register_host_fn(
            linker,
            MODULE_NAME,
            key(name, "constructor_init"),
            FuncType::new(&engine, [this.clone()], []),
            |_caller, _params, _results| Ok(()),
        )?;
    }
    Ok(())
}

/// The construct signature of the `<class>` value, `<class>Constructor#<new>`.
fn construct_key(class: &str) -> MangledName {
    crate::mangle::construct_signature(&crate::mangle::prelude(&format!("{class}Constructor")))
}

/// Declare the construct signatures' value symbols, which route `new` through
/// the `TextEncoder` and `TextDecoder` values to their host fns.
pub fn declare(defs: &mut PackageDeclaration) {
    for codec in Codec::ALL {
        let name = codec.name();
        declare_method(
            defs,
            name,
            construct_key(name),
            Vec::new(),
            Type::prelude_class(name, Vec::new()),
        );
    }
}

/// The class `value` is an instance of, directly or through a subclass.
pub(crate) fn codec_of(
    caller: &mut wasmtime::Caller<'_, StoreData>,
    value: &Val,
) -> wasmtime::Result<Option<Codec>> {
    for codec in Codec::ALL {
        if codec.class(caller)?.is_instance(caller, value)? {
            return Ok(Some(codec));
        }
    }
    Ok(None)
}

/// Build the class `codec` against this store's slot funcs and define its
/// vtable global. Runs after [`install`] registered the funcs on `linker`.
pub(crate) fn install_class(
    linker: &mut Linker<StoreData>,
    store: &mut Store<StoreData>,
    intr: &IntrinsicTypes,
    string_vtable: Val,
    codec: Codec,
) -> wasmtime::Result<HostClass> {
    let universal =
        crate::runtime::prelude::vtable::tagged_object_universal_slots(store, intr, codec.tag());
    HostClass::install(
        linker,
        store,
        intr,
        string_vtable,
        HostClassSpec {
            key: &crate::mangle::prelude(codec.name()),
            internal_slots: &[],
            slots: codec.slots(),
            universal,
        },
    )
}

fn method(params: Vec<crate::Param>, ret: Type, doc: &str) -> crate::MethodSig {
    crate::MethodSig {
        overloads: Vec::new(),
        optional: false,
        generics: Default::default(),
        params,
        ret,
        predicate: None,
        doc: crate::runtime::prelude::declaration::doc(doc),
        private_name: false,
        abstract_member: false,
        inherited_from: None,
        reads_this: false,
    }
}

/// A stateless class with one method and a public constructor taking nothing.
fn class_kind(member: &str, sig: crate::MethodSig, doc: &str) -> crate::TypeKind {
    use std::collections::BTreeMap;
    crate::TypeKind::Class {
        abstract_class: false,
        generics: Default::default(),
        fields: BTreeMap::new(),
        narrowing_checks: BTreeMap::new(),
        methods: BTreeMap::from([(member.to_string(), sig)]),
        method_visibility: BTreeMap::new(),
        accessors: Vec::new(),
        constructor: Vec::new(),
        constructor_visibility: crate::Visibility::Public,
        statics: BTreeMap::new(),
        static_visibility: BTreeMap::new(),
        static_fields: BTreeMap::new(),
        static_accessors: Vec::new(),
        extends: None,
        implements: Vec::new(),
        doc: crate::runtime::prelude::declaration::doc(doc),
    }
}

/// The type surface this module implements: its slice of the prelude
/// declaration (see `declaration::prelude_package_declaration`).
pub(crate) fn declare_types(defs: &mut crate::PackageDeclaration) {
    use crate::runtime::prelude::declaration::doc;
    use crate::{Dispatch, Span, TypeKind, TypeSymbol, ValueKind, ValueSymbol};
    use std::collections::BTreeMap;
    for codec in Codec::ALL {
        let name = codec.name();
        defs.types.insert(
            name.to_string(),
            TypeSymbol {
                name: name.to_string(),
                mangled_name: crate::mangle::prelude(name),
                declaration_span: Span::at(crate::FileId::PRELUDE),
                kind: codec.declaration(),
                type_only: false,
            },
        );
        let constructor = format!("{name}Constructor");
        defs.types.insert(
            constructor.clone(),
            TypeSymbol {
                name: constructor.clone(),
                mangled_name: crate::mangle::prelude(&constructor),
                declaration_span: Span::at(crate::FileId::PRELUDE),
                kind: TypeKind::Interface {
                    extends: Vec::new(),
                    index: None,
                    more_indexes: Vec::new(),
                    generics: Default::default(),
                    methods: BTreeMap::new(),
                    properties: BTreeMap::new(),
                    call: None,
                    construct: Some(method(
                        Vec::new(),
                        Type::prelude_class(name, Vec::new()),
                        codec.construct_doc(),
                    )),
                    dispatch: Dispatch::Static,
                    doc: doc(&format!(
                        "/** Constructor object for `{name}`. Accessed via the global `{name}` binding — call `new {name}()`. */"
                    )),
                },
                type_only: false,
            },
        );
        defs.values.insert(
            name.to_string(),
            ValueSymbol {
                name: name.to_string(),
                mangled_name: crate::mangle::prelude(name),
                declaration_span: Span::at(crate::FileId::PRELUDE),
                kind: ValueKind::Const {
                    ty: Type::prelude_interface(constructor, Vec::new()),
                    doc: doc(&format!("/** The `{name}` constructor. */")),
                },
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each class's slot table follows the declaration the guest lays out the
    /// vtable from.
    #[test]
    fn slots_follow_the_declaration() {
        let mut defs = crate::PackageDeclaration::with_package(MODULE_NAME);
        declare_types(&mut defs);
        for codec in Codec::ALL {
            host_class::assert_slots_follow(&defs.types[codec.name()].kind, codec.slots());
        }
    }
}
