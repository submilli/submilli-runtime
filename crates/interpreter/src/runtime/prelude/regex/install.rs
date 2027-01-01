//! ABI wiring for the `RegExp` class, the `RegExpConstructor` value behind
//! `RegExp(…)` and `RegExp.escape`, the match arrays and the `String`
//! regex-arm methods: registers each under its dispatch key and declares the
//! surface codegen routes through. The class itself (vtable, field names,
//! closures) is built per store by [`install_class`]; see
//! [`crate::runtime::host_class`]. The match/glue logic lives in the parent
//! module; matching itself stays in `submilli:regex`.

use crate::runtime::host::{abi_arg, abi_result};
use std::collections::BTreeMap;
use wasmtime::{FuncType, HeapType, Linker, RefType, Store, StructType, Val, ValType};

use crate::runtime::StoreData;
use crate::runtime::host::{
    intrinsic_array_type, intrinsic_string_type, register_host_fn, register_host_fn_async,
};
use crate::runtime::host_class::{self, HostClass, HostClassSpec, SlotDecl};
use crate::runtime::intrinsic_types::{IntrinsicTypes, build_intrinsic_types};
use crate::runtime::prelude::{MODULE_NAME, declare_method};
use crate::{MangledName, PackageDeclaration, Param, Type};

/// The internal slot holding the compiled regex, its source, flags and
/// `lastIndex`: JavaScript's `[[RegExpMatcher]]`. Not an identifier, so no
/// subclass field can collide with it.
const REGEXP_MATCHER: &str = "[[RegExpMatcher]]";

/// The vtable slots, in vtable order.
const SLOTS: [SlotDecl; 12] = [
    SlotDecl::new("exec", 1),
    SlotDecl::new("get dotAll", 0),
    SlotDecl::new("get flags", 0),
    SlotDecl::new("get global", 0),
    SlotDecl::new("get ignoreCase", 0),
    SlotDecl::new("get lastIndex", 0),
    SlotDecl::new("get multiline", 0),
    SlotDecl::new("get source", 0),
    SlotDecl::new("get sticky", 0),
    SlotDecl::new("get unicode", 0),
    SlotDecl::new("set lastIndex", 1),
    SlotDecl::new("test", 1).returns_boolean(),
];

fn regex_key(method: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("RegExp"), method)
}

fn ctor_key(method: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("RegExpConstructor"), method)
}

fn string_key(method: &str) -> MangledName {
    crate::mangle::extend(&crate::mangle::prelude("String"), method)
}

fn ref_to(struct_ty: StructType) -> ValType {
    ValType::Ref(RefType::new(false, HeapType::ConcreteStruct(struct_ty)))
}

/// The `RegExp` instance type, as the guest reconstructs it.
pub(crate) fn instance_type(
    engine: &wasmtime::Engine,
    intr: &IntrinsicTypes,
) -> wasmtime::Result<StructType> {
    host_class::instance_type(engine, intr, &SLOTS)
}

/// The six boolean flag getters, as `(property, bitmask)`.
const FLAG_GETTERS: [(&str, i32); 6] = [
    ("global", 1 << 0),
    ("ignoreCase", 1 << 1),
    ("multiline", 1 << 2),
    ("dotAll", 1 << 3),
    ("unicode", 1 << 4),
    ("sticky", 1 << 5),
];

#[allow(clippy::too_many_lines)]
pub fn install(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    let engine = linker.engine().clone();
    let intr = build_intrinsic_types(&engine)?;
    // `(ref null $Object)` — the erased receiver of every Direct-dispatch object
    // interface, and the lowering of `RegExp`/`RegExpMatch`/`string | RegExp`.
    let obj = ValType::Ref(RefType::new(
        true,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    let string = ref_to(intrinsic_string_type(&engine)?);
    // `string | function`: a mixed union of non-null members lowers to `(ref $Object)`.
    let replacement = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    let array = ref_to(intrinsic_array_type(&engine)?);
    let num = ValType::F64;
    let ft = |params: Vec<ValType>, results: Vec<ValType>| FuncType::new(&engine, params, results);

    let m = MODULE_NAME;

    let instance = ref_to(instance_type(&engine, &intr)?);
    // `(ref $Object)`: a receiver, or an argument that is a union of
    // non-null objects (`string | RegExp`).
    let object = ValType::Ref(RefType::new(
        false,
        HeapType::ConcreteStruct(intr.object.clone()),
    ));
    let slot = |name: &str| host_class::slot_type(&engine, &intr, &SLOTS, name);

    // --- RegExpConstructor (Static: no receiver) --------------------------
    register_host_fn(
        linker,
        m,
        crate::mangle::construct_signature(&crate::mangle::prelude("RegExpConstructor")),
        ft(vec![object.clone(), obj.clone()], vec![instance.clone()]),
        |caller, params, results| {
            *abi_result(results, 0)? =
                super::construct_from_pattern(caller, abi_arg(params, 0)?, abi_arg(params, 1)?)?;
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        m,
        crate::mangle::call_signature(&crate::mangle::prelude("RegExpConstructor")),
        ft(vec![object.clone(), obj.clone()], vec![instance.clone()]),
        |caller, params, results| {
            *abi_result(results, 0)? =
                super::call_constructor(caller, abi_arg(params, 0)?, abi_arg(params, 1)?)?;
            Ok(())
        },
    )?;

    register_host_fn(
        linker,
        m,
        ctor_key("escape"),
        ft(vec![string.clone()], vec![string.clone()]),
        |caller, params, results| {
            let units = crate::runtime::prelude::vtable::read_string_units(
                &mut *caller,
                abi_arg(params, 0)?,
                "RegExp.escape",
            )?;
            crate::runtime::fuel::charge(
                &mut *caller,
                crate::runtime::fuel::SCAN,
                units.len() as u64,
            )?;
            let escaped = super::escape_units(&units);
            let st = crate::runtime::host::write_submilli_string_struct_units(caller, &escaped)?;
            *abi_result(results, 0)? = Val::AnyRef(Some(st.to_anyref()));
            Ok(())
        },
    )?;

    // --- The `RegExp` class: constructor, ctor-init and vtable slots ------
    // A host constructor gets its declared default at the call, so `flags` is
    // `undefined` when omitted.
    register_host_fn(
        linker,
        m,
        regex_key("constructor"),
        ft(vec![obj.clone(), obj.clone()], vec![instance]),
        |caller, params, results| {
            *abi_result(results, 0)? =
                super::construct_from_pattern(caller, abi_arg(params, 0)?, abi_arg(params, 1)?)?;
            Ok(())
        },
    )?;
    // `super(source, flags?)` of a subclass, on the instance its constructor made.
    register_host_fn(
        linker,
        m,
        regex_key("constructor_init"),
        ft(vec![object.clone(), obj.clone(), obj.clone()], Vec::new()),
        |caller, params, _results| {
            super::construct_into(
                caller,
                abi_arg(params, 0)?,
                abi_arg(params, 1)?,
                abi_arg(params, 2)?,
            )
        },
    )?;
    register_host_fn(
        linker,
        m,
        regex_key("test"),
        slot("test")?,
        |caller, params, results| {
            *abi_result(results, 0)? = Val::I32(i32::from(super::test(caller, params)?));
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        m,
        regex_key("exec"),
        slot("exec")?,
        |caller, params, results| {
            *abi_result(results, 0)? = super::exec(caller, params)?;
            Ok(())
        },
    )?;
    for (name, field) in [("source", 3usize), ("flags", 4usize)] {
        let getter = crate::codegen::classes::accessor_getter_name(name);
        register_host_fn(
            linker,
            m,
            regex_key(&getter),
            slot(&getter)?,
            move |caller, params, results| {
                *abi_result(results, 0)? = super::string_field(caller, params, field)?;
                Ok(())
            },
        )?;
    }
    register_host_fn(
        linker,
        m,
        regex_key("get lastIndex"),
        slot("get lastIndex")?,
        |caller, params, results| {
            let index = super::last_index_getter(caller, params)?;
            *abi_result(results, 0)? = Val::AnyRef(Some(
                crate::runtime::host::write_boxed_number_struct(caller, index)?.to_anyref(),
            ));
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        m,
        regex_key("set lastIndex"),
        slot("set lastIndex")?,
        |caller, params, results| {
            // A typed write passes a number; a write through a looser
            // structural view may not, and `lastIndex` holds only numbers.
            let number = crate::runtime::intrinsic_types::intrinsic_types(&mut *caller)?
                .boxed_number
                .clone();
            if !crate::runtime::prelude::collection::is_a(caller, abi_arg(params, 1)?, &number)? {
                return Err(crate::runtime::host::type_error(
                    "RegExp#lastIndex can only be set to a number",
                ));
            }
            let value = crate::runtime::host::read_boxed_number(
                caller,
                abi_arg(params, 1)?,
                "RegExp#lastIndex",
            )?;
            super::set_last_index(caller, abi_arg(params, 0)?, value)?;
            *abi_result(results, 0)? = crate::runtime::prelude::undefined::value(caller)?;
            Ok(())
        },
    )?;
    for (name, mask) in FLAG_GETTERS {
        let getter = crate::codegen::classes::accessor_getter_name(name);
        register_host_fn(
            linker,
            m,
            regex_key(&getter),
            slot(&getter)?,
            move |caller, params, results| {
                let set = super::flag(caller, params, mask)?;
                *abi_result(results, 0)? =
                    crate::runtime::prelude::iterator::box_boolean(caller, set)?;
                Ok(())
            },
        )?;
    }

    for interface in ["RegExpMatchArray", "RegExpExecArray"] {
        for name in ["index", "input", "groups"] {
            let required = interface == "RegExpExecArray" && name != "groups";
            let result = if required && name == "index" {
                num.clone()
            } else if required {
                string.clone()
            } else {
                obj.clone()
            };
            register_host_fn(
                linker,
                m,
                crate::mangle::extend(&crate::mangle::prelude(interface), name),
                ft(vec![obj.clone()], vec![result]),
                move |caller, params, results| {
                    let value = super::match_metadata(caller, params, name)?;
                    *abi_result(results, 0)? = if required && name == "index" {
                        Val::F64(crate::runtime::json::boxed_number(caller, value)?.to_bits())
                    } else {
                        value
                    };
                    Ok(())
                },
            )?;
        }
    }

    // --- String regex-arm methods (receiver: $string) ---------------------
    register_host_fn(
        linker,
        m,
        string_key("match"),
        ft(vec![string.clone(), object.clone()], vec![obj.clone()]),
        |caller, params, results| {
            *abi_result(results, 0)? = super::string_match(caller, params)?;
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        m,
        string_key("search"),
        ft(vec![string.clone(), object.clone()], vec![num.clone()]),
        |caller, params, results| {
            *abi_result(results, 0)? = Val::F64(super::string_search(caller, params)?.to_bits());
            Ok(())
        },
    )?;
    register_host_fn(
        linker,
        m,
        string_key("matchAll"),
        ft(vec![string.clone(), object.clone()], vec![obj.clone()]),
        |caller, params, results| {
            *abi_result(results, 0)? = super::string_match_all(caller, params)?;
            Ok(())
        },
    )?;
    register_host_fn_async(
        linker,
        m,
        string_key("replace"),
        ft(
            vec![string.clone(), object.clone(), replacement.clone()],
            vec![string.clone()],
        ),
        |caller, params, results| {
            Box::pin(async move {
                *abi_result(results, 0)? = super::string_replace_any(caller, params, false).await?;
                Ok(())
            })
        },
    )?;
    register_host_fn_async(
        linker,
        m,
        string_key("replaceAll"),
        ft(
            vec![string.clone(), object.clone(), replacement.clone()],
            vec![string.clone()],
        ),
        |caller, params, results| {
            Box::pin(async move {
                *abi_result(results, 0)? = super::string_replace_any(caller, params, true).await?;
                Ok(())
            })
        },
    )?;
    register_host_fn(
        linker,
        m,
        string_key("split"),
        ft(
            vec![string.clone(), object.clone(), num.clone()],
            vec![array.clone()],
        ),
        |caller, params, results| {
            *abi_result(results, 0)? = super::string_split(caller, params)?;
            Ok(())
        },
    )?;
    Ok(())
}

/// Build the class against this store's slot funcs and define its vtable
/// global. Runs after [`install`] registered the funcs on `linker`.
pub(crate) fn install_class(
    linker: &mut Linker<StoreData>,
    store: &mut Store<StoreData>,
    intr: &IntrinsicTypes,
    string_vtable: Val,
) -> wasmtime::Result<HostClass> {
    let universal = crate::runtime::prelude::vtable::regexp_universal_slots(store, intr)?;
    HostClass::install(
        linker,
        store,
        intr,
        string_vtable,
        HostClassSpec {
            key: &crate::mangle::prelude("RegExp"),
            internal_slots: &[REGEXP_MATCHER],
            slots: &SLOTS,
            universal,
        },
    )
}

pub fn declare(defs: &mut PackageDeclaration) {
    // Receivers/args lower per `value_type`: prelude-interface refs and unions
    // of objects → `(ref null $Object)`, `Type::String` → `(ref $string)`,
    // `Type::Array` → `(ref $Array)`, the `RegExp` class → `(ref $RegExp)`.
    let regexp = || Type::prelude_class("RegExp", Vec::new());
    let regexp_match = || Type::prelude_interface("RegExpMatchArray".to_string(), Vec::new());
    let match_or_null = || Type::Union(vec![regexp_match(), Type::Null]);

    declare_method(
        defs,
        "escape",
        ctor_key("escape"),
        vec![Param::new("string", Type::String)],
        Type::String,
    );
    for key in [
        crate::mangle::construct_signature(&crate::mangle::prelude("RegExpConstructor")),
        crate::mangle::call_signature(&crate::mangle::prelude("RegExpConstructor")),
    ] {
        declare_method(defs, "RegExp", key, constructor_params(), regexp());
    }

    for interface in ["RegExpMatchArray", "RegExpExecArray"] {
        let receiver = Type::prelude_interface(interface.to_string(), Vec::new());
        for (name, base) in [
            ("index", Type::Number),
            ("input", Type::String),
            ("groups", groups_type()),
        ] {
            let ty = if interface == "RegExpMatchArray" && name != "groups" {
                Type::union(vec![base, Type::Undefined])
            } else {
                base
            };
            declare_method(
                defs,
                name,
                crate::mangle::extend(&crate::mangle::prelude(interface), name),
                vec![Param::new("self", receiver.clone())],
                ty,
            );
        }
    }

    // String regex-arm methods
    let s = || Param::new("s", Type::String);
    let string_or_regexp = || Type::Union(vec![Type::String, regexp()]);
    declare_method(
        defs,
        "match",
        string_key("match"),
        vec![s(), Param::new("re", string_or_regexp())],
        match_or_null(),
    );
    declare_method(
        defs,
        "search",
        string_key("search"),
        vec![s(), Param::new("re", string_or_regexp())],
        Type::Number,
    );
    declare_method(
        defs,
        "matchAll",
        string_key("matchAll"),
        vec![s(), Param::new("re", string_or_regexp())],
        Type::prelude_interface(
            "Iterator".to_string(),
            vec![Type::prelude_interface(
                "RegExpExecArray".to_string(),
                Vec::new(),
            )],
        ),
    );
    for name in ["replace", "replaceAll"] {
        declare_method(
            defs,
            name,
            string_key(name),
            vec![
                s(),
                Param::new("search", string_or_regexp()),
                Param::new("replacement", replacement_type()),
            ],
            Type::String,
        );
    }
    declare_method(
        defs,
        "split",
        string_key("split"),
        vec![
            s(),
            Param::new("separator", string_or_regexp()),
            Param::new("limit", Type::Number),
        ],
        Type::Array(Box::new(Type::String)),
    );
}

/// The type/interface surface this module implements — its slice of the
/// prelude declaration (see `declaration::prelude_package_declaration`).
#[allow(clippy::too_many_lines)]
pub(crate) fn declare_types(defs: &mut crate::PackageDeclaration) {
    use crate::runtime::prelude::declaration::doc;
    use crate::{
        AccessorSig, Dispatch, FieldSig, MethodSig, Param, PropertySig, Span, Type, TypeKind,
        TypeSymbol, ValueKind, ValueSymbol, Visibility,
    };
    use std::collections::BTreeMap;
    let regex_string_prop_doc = "/** The pattern as a regex literal writes it between its `/`s: a `/` or a line break in it is escaped, and an empty pattern is `(?:)`. */";
    let regex_flags_doc = "/** The flag string in source order — any subset of `gimsuy`. */";
    let regex_last_index_doc = "/** Where the next `g` or `y` match starts; matching advances it, and a failed match resets it to 0. Writable, as in JavaScript; it holds an integer, so a fractional write reads back truncated. */";
    let regex_global_doc = "/** `true` if the regex was constructed with the `g` flag. */";
    let regex_ignore_case_doc =
        "/** `true` if the regex was constructed with the `i` flag (case-insensitive matching). */";
    let regex_multiline_doc = "/** `true` if the regex was constructed with the `m` flag (`^` / `$` match line boundaries). */";
    let regex_dot_all_doc =
        "/** `true` if the regex was constructed with the `s` flag (`.` matches newlines). */";
    let regex_unicode_doc = "/** `true` if the regex was constructed with the `u` flag. */";
    let regex_sticky_doc = "/** `true` if the regex was constructed with the `y` flag (sticky / anchored at `lastIndex`). */";
    let field = |ty: Type, readonly: bool, doc_text: &'static str| FieldSig {
        ty,
        visibility: Visibility::Public,
        readonly,
        optional: false,
        method: false,
        over_prototype: false,
        abstract_property: false,
        doc: doc(doc_text),
        private_name: false,
        inherited_from: None,
    };
    let mut fields = BTreeMap::from([
        (
            REGEXP_MATCHER.to_string(),
            FieldSig {
                visibility: Visibility::Private,
                doc: None,
                ..field(Type::Unknown, true, "")
            },
        ),
        (
            "source".to_string(),
            field(Type::String, true, regex_string_prop_doc),
        ),
        (
            "flags".to_string(),
            field(Type::String, true, regex_flags_doc),
        ),
        (
            "lastIndex".to_string(),
            field(Type::Number, false, regex_last_index_doc),
        ),
    ]);
    for (name, doc_text) in [
        ("global", regex_global_doc),
        ("ignoreCase", regex_ignore_case_doc),
        ("multiline", regex_multiline_doc),
        ("dotAll", regex_dot_all_doc),
        ("unicode", regex_unicode_doc),
        ("sticky", regex_sticky_doc),
    ] {
        fields.insert(name.to_string(), field(Type::Boolean, true, doc_text));
    }
    // Every property is an accessor on the prototype, as in JavaScript, where
    // the flags and `source` are getters; `lastIndex` is an own data property
    // there, which a getter/setter pair stands for here.
    let mut accessors: Vec<AccessorSig> = fields
        .iter()
        .filter(|(name, _)| name.as_str() != REGEXP_MATCHER)
        .map(|(name, field)| AccessorSig::Getter {
            name: name.clone(),
            ret_ty: field.ty.clone(),
            private_name: false,
            abstract_member: false,
        })
        .collect();
    accessors.push(AccessorSig::Setter {
        name: "lastIndex".to_string(),
        param: Param::new("value", Type::Number),
        private_name: false,
        abstract_member: false,
    });
    let method = |params: Vec<Param>, ret: Type, doc_text: &'static str| MethodSig {
        overloads: Vec::new(),
        optional: false,
        generics: Default::default(),
        params,
        ret,
        predicate: None,
        doc: doc(doc_text),
        private_name: false,
        abstract_member: false,
        inherited_from: None,
        reads_this: false,
    };
    defs.types.insert(
        "RegExp".to_string(),
        TypeSymbol {
            name: "RegExp".to_string(),
            mangled_name: crate::mangle::prelude("RegExp"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Class {
                abstract_class: false,
                generics: Default::default(),
                fields,
                narrowing_checks: BTreeMap::new(),
                methods: BTreeMap::from([
                    (
                        "test".to_string(),
                        method(
                            vec![Param::new("s", Type::String)],
                            Type::Boolean,
                            "/**\n * Returns `true` if the pattern matches anywhere in `s`. Under `g` or `y` advances `this.lastIndex` past the match (or resets it to 0 on no match).\n * @param s The string to test.\n */",
                        ),
                    ),
                    (
                        "exec".to_string(),
                        method(
                            vec![Param::new("s", Type::String)],
                            Type::Union(vec![
                                Type::prelude_interface("RegExpExecArray".to_string(), Vec::new()),
                                Type::Null,
                            ]),
                            "/**\n * Find the next match in `s`. Returns the match descriptor (`match`, `index`, `input`) or `null`. Under `g` or `y` advances `this.lastIndex` past the match.\n * @param s The string to search.\n */",
                        ),
                    ),
                ]),
                method_visibility: BTreeMap::new(),
                accessors,
                constructor: constructor_params(),
                constructor_visibility: Visibility::Public,
                statics: BTreeMap::new(),
                static_visibility: BTreeMap::new(),
                static_fields: BTreeMap::new(),
                static_accessors: Vec::new(),
                extends: None,
                implements: Vec::new(),
                doc: doc(
                    "/** Compiled regular expression. Lookaround and backreferences are unsupported. Construct one with a literal, `/a+/g`, or `new RegExp(source, flags?)`; `RegExp(…)` without `new` and `RegExp.escape` are on the `RegExp` value. A subclass may override any member, but `test`, `toString` and the string methods (`match`, `replace`, `split`, …) read the regex itself, never an overridden `exec`, `source` or `flags`. */",
                ),
            },
            type_only: false,
        },
    );

    for interface in ["RegExpMatchArray", "RegExpExecArray"] {
        let optional = interface == "RegExpMatchArray";
        let property = |ty, optional| PropertySig {
            ty: if optional {
                Type::union(vec![ty, Type::Undefined])
            } else {
                ty
            },
            readonly: true,
            intrinsic: false,
            optional: false,
            doc: None,
        };
        defs.types.insert(interface.to_string(), TypeSymbol {
            name: interface.to_string(), mangled_name: crate::mangle::prelude(interface),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Interface { extends: vec![Type::prelude_interface("Array".to_string(), vec![Type::regexp_element()])], index: Some(crate::runtime::prelude::declaration::numeric_index(Type::String, false)), more_indexes: Vec::new(), generics: Default::default(), methods: BTreeMap::new(),
                properties: BTreeMap::from([
                    // Numeric keys lower to array reads, so no host getter is imported.
                    ("0".to_string(), PropertySig { readonly: false, intrinsic: true, ..property(Type::String, false) }),
                    ("index".to_string(), property(Type::Number, optional)),
                    ("input".to_string(), property(Type::String, optional)),
                    ("groups".to_string(), property(groups_type(), false)),
                ]),
                call: None,
                construct: None,
                dispatch: Dispatch::Direct,
                doc: doc("/** Array of matches: [0] is the full match, followed by captures. Unmatched captures are undefined. */"),
            },
            type_only: false,
        });
    }

    defs.types.insert(
        "RegExpConstructor".to_string(),
        TypeSymbol {
            name: "RegExpConstructor".to_string(),
            mangled_name: crate::mangle::prelude("RegExpConstructor"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: TypeKind::Interface { extends: Vec::new(), index: None, more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::from([(
                    "escape".to_string(),
                    MethodSig { overloads: Vec::new(),
                        optional: false,
                        generics: Default::default(),
                        params: vec![Param::new("string", Type::String)],
                        ret: Type::String,
                        predicate: None,
                        doc: doc(
                            "/**\n * Returns `string` with every character that has a meaning in a pattern escaped, so `new RegExp(RegExp.escape(s))` matches `s` literally.\n * @param string The text to escape.\n */",
                        ),
                        private_name: false,
                        abstract_member: false,
                        inherited_from: None,
                        reads_this: false,
                    },
                )]),
                properties: BTreeMap::new(),
                call: Some(MethodSig { overloads: Vec::new(),
                        optional: false,
                        generics: Default::default(),
                        params: constructor_params(),
                        ret: Type::prelude_class("RegExp", Vec::new()),
                        predicate: None,
                        doc: doc(
                            "/** Compile a pattern as `new RegExp` does. Returns an existing regex unchanged when flags are omitted or undefined. */",
                        ),
                        private_name: false,
                        abstract_member: false,
                        inherited_from: None,
                        reads_this: false,
                    }),
                construct: Some(MethodSig { overloads: Vec::new(),
                        optional: false,
                        generics: Default::default(),
                        params: constructor_params(),
                        ret: Type::prelude_class("RegExp", Vec::new()),
                        predicate: None,
                        doc: doc(
                            "/**\n * Construct a fresh `RegExp` from a pattern string or an existing regex. Throws SyntaxError on an invalid pattern or flags.\n * @param source The JS regex pattern (without delimiters), or a regex to copy.\n * @param flags Any subset of `gimsuy`; omitted or undefined flags inherit from a regex source, otherwise default to an empty string.\n */",
                        ),
                        private_name: false,
                        abstract_member: false,
                        inherited_from: None,
                        reads_this: false,
                    }),
                dispatch: Dispatch::Static,
                doc: doc(
                    "/** Constructor object for `RegExp`. Call `RegExp(source, flags?)` or `new RegExp(source, flags?)`. */",
                ),
            },
            type_only: false,
        },
    );

    defs.values.insert(
        "RegExp".to_string(),
        ValueSymbol {
            name: "RegExp".to_string(),
            mangled_name: crate::mangle::prelude("RegExp"),
            declaration_span: Span::at(crate::FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: Type::prelude_interface("RegExpConstructor".to_string(), Vec::new()),
                doc: doc("/** The `RegExp` constructor. */"),
            },
            type_only: false,
        },
    );
}

fn constructor_params() -> Vec<Param> {
    vec![
        Param::new(
            "source",
            Type::union(vec![
                Type::String,
                Type::prelude_class("RegExp", Vec::new()),
            ]),
        ),
        Param::with_default(
            "flags",
            Type::union(vec![Type::String, Type::Undefined]),
            crate::DefaultValue::Undefined,
        ),
    ]
}

/// How many arguments a replacer function can take: the match, then up to
/// five captures with the offset and input after them.
const REPLACER_ARITY: usize = 8;

/// `replace`'s and `replaceAll`'s replacement: a template string, or a
/// function of the match. tsc's lib types it `(substring: string, ...args:
/// any[]) => string`; the front ends take no function of fixed parameters for
/// a rest one, so the arguments after the match are optional `unknown`s instead.
pub(crate) fn replacement_type() -> Type {
    let mut params = vec![Type::String];
    params.resize(REPLACER_ARITY, Type::Unknown);
    Type::union(vec![
        Type::String,
        Type::Function {
            generics: Default::default(),
            params,
            optional: REPLACER_ARITY - 1,
            ret: Box::new(Type::String),
            predicate: None,
            has_rest: false,
        },
    ])
}

pub(crate) fn groups_type() -> Type {
    Type::union(vec![
        Type::Object {
            more_indexes: Vec::new(),
            fields: BTreeMap::new(),
            index: Some(crate::IndexSignature {
                string_keyof_includes_number: false,
                key: Box::new(crate::Type::String),
                value: Box::new(Type::regexp_element()),
                readonly: false,
            }),
        },
        Type::Undefined,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host's slot table follows the declaration the guest lays out the
    /// vtable from: every method and accessor half, sorted by name, each with
    /// its arity, and a `boolean` result where a method returns one.
    #[test]
    fn slots_follow_the_declaration() {
        let mut defs = crate::PackageDeclaration::with_package(MODULE_NAME);
        declare_types(&mut defs);
        host_class::assert_slots_follow(&defs.types["RegExp"].kind, &SLOTS);
    }
}
