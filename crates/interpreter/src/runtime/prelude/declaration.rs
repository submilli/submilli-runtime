//! The prelude's declaration: the full typed interface/type surface plus the
//! cached package assembly codegen and the typechecker consume.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::{
    Dispatch, DocComment, FileId, MethodSig, PackageDeclaration, Param, PropertySig, Span, Type,
    TypeKind, TypeSymbol, ValueKind, ValueSymbol,
};

/// All prelude builtins document themselves; their docs are attributed to the
/// prelude's reserved [`FileId`]. Shadows [`crate::doc`] so call sites stay terse.
pub(crate) fn doc(literal: &str) -> Option<DocComment> {
    crate::doc(FileId::PRELUDE, literal)
}

/// A non-generic `Temporal.<local>` reference whose nominal identity matches
/// the `TypeSymbol` the namespace registers (`extend(prelude("Temporal"),
/// local)`, `#`-segmented — distinct from the dotted registry/display name):
/// a class reference for a Temporal class (`PlainDate`), an interface
/// reference for the rest (`PlainDateConstructor`, the options bags).
pub(crate) fn temporal_ref(local: &str) -> Type {
    let name = format!("Temporal.{local}");
    let mangled = crate::mangle::extend(&crate::mangle::prelude("Temporal"), local);
    if super::temporal::TemporalClass::from_local(local).is_some() {
        Type::class_ref(crate::Package::prelude(), name, mangled, Vec::new())
    } else {
        Type::interface_ref(crate::Package::prelude(), name, mangled, Vec::new())
    }
}

pub const MODULE_NAME: &str = "submilli:prelude";

// Mutable: these back exported value-symbols (`Math.*`, `Number.*`, `NaN`,
// `Infinity`), and codegen imports every value-global mutable. None are
// referenced in another global's const-expr, so mutability is safe.
pub(crate) fn insert_temporal_plain_type(
    temporal: &mut crate::NamespaceSymbol,
    temporal_prefix: &crate::mangle::MangledName,
    class: super::temporal::TemporalClass,
    type_doc: &'static str,
    properties: &[(&str, &'static str)],
    extra_methods: Vec<(String, MethodSig)>,
    has_compare: bool,
) {
    let local = class.local();
    let self_ref = || temporal_ref(local);

    let mut methods = BTreeMap::from([
        (
            "toString".to_string(),
            super::temporal::to_string::signature(class, "/** The ISO 8601 string form. */"),
        ),
        (
            "toJSON".to_string(),
            MethodSig {
                overloads: Vec::new(),
                optional: false,
                generics: Default::default(),
                params: Vec::new(),
                ret: Type::String,
                predicate: None,
                doc: doc("/** Returns the ISO string form used by JSON.stringify. */"),
                private_name: false,
                abstract_member: false,
                inherited_from: None,
                reads_this: false,
            },
        ),
        (
            "equals".to_string(),
            MethodSig {
                overloads: Vec::new(),
                optional: false,
                generics: Default::default(),
                params: vec![Param::new("other", super::temporal::like::like_type(local))],
                ret: Type::Boolean,
                predicate: None,
                doc: doc("/** `true` if `this` and `other` denote the same value. */"),
                private_name: false,
                abstract_member: false,
                inherited_from: None,
                reads_this: false,
            },
        ),
    ]);
    methods.extend(extra_methods);

    let properties = properties
        .iter()
        .map(|(name, prop_doc)| {
            let ty = match *name {
                "monthCode" => Type::String,
                "inLeapYear" => Type::Boolean,
                _ => Type::Number,
            };
            (
                (*name).to_string(),
                PropertySig {
                    ty,
                    readonly: true,
                    intrinsic: false,
                    optional: false,
                    doc: doc(prop_doc),
                },
            )
        })
        .collect();

    temporal.types.insert(
        local.to_string(),
        TypeSymbol {
            name: format!("Temporal.{local}"),
            mangled_name: crate::mangle::extend(temporal_prefix, local),
            declaration_span: Span::at(FileId::PRELUDE),
            kind: TypeKind::Interface {
                extends: Vec::new(),
                index: None,
                more_indexes: Vec::new(),
                generics: Default::default(),
                methods,
                properties,
                call: None,
                construct: None,
                dispatch: Dispatch::Direct,
                doc: doc(type_doc),
            },
            type_only: false,
        },
    );

    let ctor_local = format!("{local}Constructor");
    let mut ctor_methods = BTreeMap::from([(
        "from".to_string(),
        MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![
                Param::new("item", super::temporal::like::like_type(local)),
                super::temporal::like::overflow_param(),
            ],
            ret: self_ref(),
            predicate: None,
            doc: doc(
                "/** Convert a Temporal value, ISO string, or ISO fields bag. Overflow defaults to constrain; reject throws RangeError. */",
            ),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        },
    )]);
    if has_compare {
        ctor_methods.insert(
            "compare".to_string(),
            MethodSig {
                overloads: Vec::new(),
                optional: false,
                generics: Default::default(),
                params: vec![
                    Param::new("a", super::temporal::like::like_type(local)),
                    Param::new("b", super::temporal::like::like_type(local)),
                ],
                ret: Type::Number,
                predicate: None,
                doc: doc(
                    "/** Orders two values: -1, 0, or 1. Usable as an Array#sort comparator. */",
                ),
                private_name: false,
                abstract_member: false,
                inherited_from: None,
                reads_this: false,
            },
        );
    }
    temporal.types.insert(
        ctor_local.clone(),
        TypeSymbol {
            name: format!("Temporal.{ctor_local}"),
            mangled_name: crate::mangle::extend(temporal_prefix, &ctor_local),
            declaration_span: Span::at(FileId::PRELUDE),
            kind: TypeKind::Interface {
                extends: Vec::new(),
                index: None,
                more_indexes: Vec::new(),
                generics: Default::default(),
                methods: ctor_methods,
                properties: BTreeMap::new(),
                call: None,
                construct: None,
                dispatch: Dispatch::Static,
                doc: doc("/** Constructor object, accessed via the `Temporal` binding. */"),
            },
            type_only: false,
        },
    );

    temporal.values.insert(
        local.to_string(),
        ValueSymbol {
            name: local.to_string(),
            mangled_name: crate::mangle::extend(temporal_prefix, local),
            declaration_span: Span::at(FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: temporal_ref(&ctor_local),
                doc: doc(type_doc),
            },
            type_only: false,
        },
    );
}

/// Prelude exports as [`PackageDeclaration`]. Hand-coded — the prelude isn't Submilli source.
pub fn prelude_package_declaration() -> PackageDeclaration {
    let mut defs = PackageDeclaration::with_package(crate::mangle::PRELUDE_PACKAGE);

    super::string::declare_types(&mut defs);
    super::number::declare_types(&mut defs);
    super::bigint::declare_types(&mut defs);
    super::date::declare_types(&mut defs);
    super::boolean::declare_types(&mut defs);
    super::array::declare_types(&mut defs);
    super::object::declare_types(&mut defs);
    super::console::declare_types(&mut defs);
    super::uint8array::declare_types(&mut defs);
    super::textcodec::declare_types(&mut defs);
    super::regex::declare_types(&mut defs);
    super::map::declare_types(&mut defs);
    super::set::declare_types(&mut defs);
    super::iterator::declare_types(&mut defs);
    super::error::declare_types(&mut defs);
    super::temporal::shared::declare_types(&mut defs);
    super::utility_types::declare_types(&mut defs);
    declare_checker_builtins(&mut defs);

    defs
}

/// Built-ins the type checker types in Rust rather than by reading these
/// declarations. They are here so `PackageDeclaration` alone describes the
/// global scope a front end builds. The checker keeps its own handling and
/// does not bind `Function` or `JSON`, so its results stay the same.
fn declare_checker_builtins(defs: &mut PackageDeclaration) {
    use std::collections::BTreeMap;

    defs.types.insert(
        "Function".to_string(),
        TypeSymbol {
            name: "Function".to_string(),
            mangled_name: crate::mangle::prelude("Function"),
            declaration_span: Span::at(FileId::PRELUDE),
            kind: TypeKind::Interface {
                extends: Vec::new(),
                index: None,
                more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::new(),
                properties: BTreeMap::from([(
                    "length".to_string(),
                    crate::PropertySig {
                        ty: Type::Number,
                        readonly: true,
                        intrinsic: false,
                        optional: false,
                        doc: doc(
                            "/** The parameters before the first optional, defaulted or rest one. */",
                        ),
                    },
                )]),
                call: None,
                construct: None,
                dispatch: Dispatch::Direct,
                doc: doc("/** A function value. */"),
            },
            type_only: false,
        },
    );

    defs.types.insert(
        "JSON".to_string(),
        TypeSymbol {
            name: "JSON".to_string(),
            mangled_name: crate::mangle::prelude("JSON"),
            declaration_span: Span::at(FileId::PRELUDE),
            kind: TypeKind::Interface {
                extends: Vec::new(),
                index: None,
                more_indexes: Vec::new(),
                generics: Default::default(),
                methods: BTreeMap::from([
                    (
                        "parse".to_string(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![Param::new("text", Type::String)],
                            ret: Type::Unknown,
                            predicate: None,
                            doc: doc(
                                "/** Parse a JSON string as unknown; use `JSON.parse(s) as T` to validate a target type. */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                    (
                        "stringify".to_string(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: vec![
                                Param::new("value", Type::Unknown),
                                Param::optional(
                                    "replacer",
                                    Type::union(vec![Type::Null, Type::Undefined]),
                                ),
                                Param::optional(
                                    "space",
                                    Type::union(vec![
                                        Type::Number,
                                        Type::String,
                                        Type::Null,
                                        Type::Undefined,
                                    ]),
                                ),
                            ],
                            ret: Type::String,
                            predicate: None,
                            doc: doc(
                                "/** Serialize a value to a JSON string. The replacer is `null` or `undefined`; `space` indents with a number or a string. */",
                            ),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                        },
                    ),
                ]),
                properties: BTreeMap::new(),
                call: None,
                construct: None,
                dispatch: Dispatch::Static,
                doc: doc(
                    "/** The `JSON` value. Calls are compiler intrinsics; this declaration names their types. */",
                ),
            },
            type_only: false,
        },
    );
    defs.values.insert(
        "JSON".to_string(),
        ValueSymbol {
            name: "JSON".to_string(),
            mangled_name: crate::mangle::prelude("JSON"),
            declaration_span: Span::at(FileId::PRELUDE),
            kind: ValueKind::Const {
                ty: Type::prelude_interface("JSON".to_string(), Vec::new()),
                doc: doc("/** `JSON.parse` and `JSON.stringify`. Call them directly. */"),
            },
            type_only: false,
        },
    );
    defs.values.insert(
        "assert".to_string(),
        ValueSymbol {
            name: "assert".to_string(),
            mangled_name: crate::mangle::prelude("assert"),
            declaration_span: Span::at(FileId::PRELUDE),
            kind: ValueKind::Function {
                overloads: Vec::new(),
                generics: Default::default(),
                params: vec![
                    Param::new("condition", Type::Boolean),
                    Param::with_default(
                        "message",
                        Type::String,
                        crate::DefaultValue::String("assertion failed".to_string()),
                    ),
                ],
                ret: Type::Void,
                type_predicate: Some(crate::TypePredicate {
                    parameter_index: 0,
                    asserted_type: Type::Unknown,
                    kind: crate::PredicateKind::AssertsTruthy,
                    subject: crate::PredicateSubject::Parameter,
                }),
                doc: doc(
                    "/** Throw `Error(message)` if `condition` is false. Compiler intrinsic — always in scope, not imported. */",
                ),
            },
            type_only: false,
        },
    );
}

/// `[n: number]: value`. `readonly` matches whether the checker allows a write.
pub(crate) fn numeric_index(value: Type, readonly: bool) -> crate::IndexSignature {
    crate::IndexSignature {
        string_keyof_includes_number: false,
        key: Box::new(Type::Number),
        value: Box::new(value),
        readonly,
    }
}

pub fn cached_runtime_package_declarations() -> (
    &'static [PackageDeclaration],
    &'static [PackageDeclaration],
    &'static [PackageDeclaration],
) {
    static CACHE: OnceLock<(
        Vec<PackageDeclaration>,
        Vec<PackageDeclaration>,
        Vec<PackageDeclaration>,
    )> = OnceLock::new();
    let (prelude, host, internal) = CACHE.get_or_init(|| {
        (
            vec![merged_prelude_declaration()],
            crate::runtime::host_package_declarations(),
            crate::runtime::internal_host_package_declarations(),
        )
    });
    (prelude, host, internal)
}

/// The single `submilli:prelude` declaration: the type/interface surface
/// declared in this file plus the value symbols declared beside their Rust
/// implementations in `runtime::prelude`. A Rust-side declaration wins
/// over a same-key value here (the handful of pre-port symbols like
/// `string_concat` are declared on both sides).
fn merged_prelude_declaration() -> PackageDeclaration {
    let host = crate::runtime::prelude::package_declaration();
    let mut prelude = prelude_without_host_overrides(prelude_package_declaration(), &host);
    prelude.types.extend(host.types);
    prelude.shapes.extend(host.shapes);
    prelude.values.extend(host.values);
    merge_namespaces(&mut prelude.namespaces, host.namespaces);
    prelude
}

fn merge_namespaces(
    into: &mut BTreeMap<String, crate::NamespaceSymbol>,
    from: BTreeMap<String, crate::NamespaceSymbol>,
) {
    for (name, mut ns) in from {
        match into.get_mut(&name) {
            Some(existing) => {
                existing.types.append(&mut ns.types);
                existing.values.append(&mut ns.values);
                merge_namespaces(&mut existing.namespaces, std::mem::take(&mut ns.namespaces));
            }
            None => {
                into.insert(name, ns);
            }
        }
    }
}

fn prelude_without_host_overrides(
    mut prelude: PackageDeclaration,
    overrides_from: &PackageDeclaration,
) -> PackageDeclaration {
    let mut overrides = BTreeSet::new();
    collect_value_overrides(&overrides_from.values, &mut overrides);
    collect_namespace_value_overrides(&overrides_from.namespaces, &mut overrides);
    prelude
        .values
        .retain(|_, value| !overrides.contains(&value.mangled_name));
    remove_namespace_value_overrides(&mut prelude.namespaces, &overrides);
    prelude
}

fn collect_value_overrides(
    values: &BTreeMap<String, ValueSymbol>,
    out: &mut BTreeSet<crate::MangledName>,
) {
    for value in values.values() {
        out.insert(value.mangled_name.clone());
    }
}

fn collect_namespace_value_overrides(
    namespaces: &BTreeMap<String, crate::NamespaceSymbol>,
    out: &mut BTreeSet<crate::MangledName>,
) {
    for namespace in namespaces.values() {
        collect_value_overrides(&namespace.values, out);
        collect_namespace_value_overrides(&namespace.namespaces, out);
    }
}

fn remove_namespace_value_overrides(
    namespaces: &mut BTreeMap<String, crate::NamespaceSymbol>,
    overrides: &BTreeSet<crate::MangledName>,
) {
    for namespace in namespaces.values_mut() {
        namespace
            .values
            .retain(|_, value| !overrides.contains(&value.mangled_name));
        remove_namespace_value_overrides(&mut namespace.namespaces, overrides);
    }
}

#[cfg(test)]
mod tests {
    use super::{MODULE_NAME, prelude_package_declaration};
    use crate::{Param, Type, TypeKind, ValueKind};

    #[test]
    fn module_name_is_prelude_namespace() {
        assert_eq!(MODULE_NAME, "submilli:prelude");
    }

    #[test]
    fn prelude_definitions_declares_builtin_interfaces() {
        // built-in capabilities are declared as interfaces.
        // String / Number / Boolean / Array / Object / Console all
        // get one entry; method-call dispatch (`find_method`) reads
        // these tables. `String` itself is still an intrinsic shape
        // (declared by every consumer's `declare_intrinsic_types`),
        // but its *interface* (the methods callable on a string) is
        // declared here.
        let defs = prelude_package_declaration();
        let mut names: Vec<&str> = defs.types.keys().map(String::as_str).collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "Array",
                "ArrayConstructor",
                "Base64Options",
                "BigInt",
                "BigIntConstructor",
                "Boolean",
                "BooleanConstructor",
                "Capitalize",
                "Console",
                "DateConstructor",
                "Error",
                "ErrorConstructor",
                "ErrorOptions",
                "Exclude",
                "Extract",
                "FlatArray",
                "Function",
                "Iterable",
                "Iterator",
                "IteratorResult",
                "IteratorReturnResult",
                "IteratorYieldResult",
                "JSON",
                "Lowercase",
                "Map",
                "MissingValueError",
                "NoAnswerError",
                "NoInfer",
                "NonNullable",
                "Number",
                "NumberConstructor",
                "Object",
                "ObjectConstructor",
                "Omit",
                "Parameters",
                "Partial",
                "PermissionDeniedError",
                "Pick",
                "QuotaExceededError",
                "RangeError",
                "RangeErrorConstructor",
                "Readonly",
                "ReadonlyMap",
                "ReadonlySet",
                "ReferenceError",
                "ReferenceErrorConstructor",
                "RegExp",
                "RegExpConstructor",
                "RegExpExecArray",
                "RegExpMatchArray",
                "Required",
                "ReturnType",
                "Set",
                "String",
                "StringConstructor",
                "SyntaxError",
                "SyntaxErrorConstructor",
                "Temporal#Duration",
                "Temporal#DurationCompareOptions",
                "Temporal#DurationConstructor",
                "Temporal#DurationFields",
                "Temporal#DurationRoundOptions",
                "Temporal#DurationToStringOptions",
                "Temporal#DurationTotalOptions",
                "Temporal#Instant",
                "Temporal#InstantConstructor",
                "Temporal#InstantRoundOptions",
                "Temporal#InstantToStringOptions",
                "Temporal#PlainDate",
                "Temporal#PlainDateConstructor",
                "Temporal#PlainDateFields",
                "Temporal#PlainDateTime",
                "Temporal#PlainDateTimeConstructor",
                "Temporal#PlainDateTimeFields",
                "Temporal#PlainDateTimeToStringOptions",
                "Temporal#PlainDateToStringOptions",
                "Temporal#PlainDateToZonedOptions",
                "Temporal#PlainMonthDay",
                "Temporal#PlainMonthDayConstructor",
                "Temporal#PlainMonthDayFields",
                "Temporal#PlainMonthDayToDateFields",
                "Temporal#PlainTime",
                "Temporal#PlainTimeConstructor",
                "Temporal#PlainTimeFields",
                "Temporal#PlainTimeToStringOptions",
                "Temporal#PlainYearMonth",
                "Temporal#PlainYearMonthConstructor",
                "Temporal#PlainYearMonthFields",
                "Temporal#PlainYearMonthToDateFields",
                "Temporal#SinceUntilOptions",
                "Temporal#ZonedDateTime",
                "Temporal#ZonedDateTimeConstructor",
                "Temporal#ZonedDateTimeFields",
                "Temporal#ZonedDateTimeRoundOptions",
                "Temporal#ZonedDateTimeToStringOptions",
                "TextDecoder",
                "TextDecoderConstructor",
                "TextEncoder",
                "TextEncoderConstructor",
                "TimeoutError",
                "TypeError",
                "TypeErrorConstructor",
                "URIError",
                "URIErrorConstructor",
                "Uint8Array",
                "Uint8ArrayConstructor",
                "Uncapitalize",
                "Uppercase",
            ]
        );
        for name in &names {
            // The `IteratorResult` family, the readonly collection views and
            // the utility types are `TypeKind::Alias`, not `Interface`. Skip
            // them here — the kind invariant only applies to the interface
            // declarations.
            if crate::typechecker::infer::utility_types::utility(&crate::mangle::prelude(name))
                .is_some()
            {
                assert!(matches!(&defs.types[*name].kind, TypeKind::Alias { .. }));
                continue;
            }
            if matches!(
                *name,
                "IteratorResult"
                    | "IteratorReturnResult"
                    | "IteratorYieldResult"
                    | "ReadonlyMap"
                    | "ReadonlySet",
            ) {
                continue;
            }
            // `Error` and its built-in subclasses, `Map`, `Set`, `RegExp`, the
            // Temporal types, `TextEncoder` and `TextDecoder` are the
            // prelude-declared classes (host-implemented).
            if matches!(
                *name,
                "Error"
                    | "TextEncoder"
                    | "TextDecoder"
                    | "Temporal#Instant"
                    | "Temporal#Duration"
                    | "Temporal#ZonedDateTime"
                    | "Temporal#PlainDate"
                    | "Temporal#PlainTime"
                    | "Temporal#PlainDateTime"
                    | "Temporal#PlainYearMonth"
                    | "Temporal#PlainMonthDay"
                    | "Map"
                    | "Set"
                    | "QuotaExceededError"
                    | "TimeoutError"
                    | "MissingValueError"
                    | "RangeError"
                    | "ReferenceError"
                    | "TypeError"
                    | "SyntaxError"
                    | "URIError"
                    | "PermissionDeniedError"
                    | "NoAnswerError"
                    | "RegExp"
            ) {
                assert!(matches!(&defs.types[*name].kind, TypeKind::Class { .. }));
                continue;
            }
            match &defs.types[*name].kind {
                TypeKind::Interface { .. } => {}
                other => panic!("expected Interface for {name}, got {other:?}"),
            }
        }
    }

    #[test]
    fn prelude_definitions_lists_runtime_functions_and_string_constants() {
        let defs = prelude_package_declaration();
        let names: Vec<&str> = defs.values.keys().map(String::as_str).collect();
        // BTreeMap iteration is alphabetical. `console` is a `Console`
        // object, a global the host defines.
        assert_eq!(
            names,
            vec![
                "Array",
                "BigInt",
                "Boolean",
                "Date",
                "Error",
                "Infinity",
                "JSON",
                "NaN",
                "Number",
                "Object",
                "RangeError",
                "ReferenceError",
                "RegExp",
                "String",
                "SyntaxError",
                "TextDecoder",
                "TextEncoder",
                "TypeError",
                "URIError",
                "Uint8Array",
                "assert",
                "console",
                "isFinite",
                "isNaN",
                "string_cmp",
                "string_comma",
                "string_concat",
                "string_eq",
                "string_false",
                "string_index",
                "string_length",
                "string_null",
                "string_object_function",
                "string_object_object",
                "string_true",
            ]
        );

        match &defs.values["string_concat"].kind {
            ValueKind::Function { params, ret, .. } => {
                assert_eq!(
                    params,
                    &[Param::anon(Type::String), Param::anon(Type::String)]
                );
                assert_eq!(*ret, Type::String);
            }
            other => panic!("expected Function, got {other:?}"),
        }
        match &defs.values["string_eq"].kind {
            ValueKind::Function { params, ret, .. } => {
                assert_eq!(
                    params,
                    &[Param::anon(Type::String), Param::anon(Type::String)]
                );
                assert_eq!(*ret, Type::Boolean);
            }
            other => panic!("expected Function, got {other:?}"),
        }
        match &defs.values["string_length"].kind {
            ValueKind::Function { params, ret, .. } => {
                assert_eq!(params, &[Param::anon(Type::String)]);
                assert_eq!(*ret, Type::Number);
            }
            other => panic!("expected Function, got {other:?}"),
        }
        for constant in [
            "string_true",
            "string_false",
            "string_comma",
            "string_object_object",
            "string_object_function",
            "string_null",
        ] {
            match &defs.values[constant].kind {
                ValueKind::Const { ty, .. } => assert_eq!(*ty, Type::String),
                other => panic!("expected Const, got {other:?}"),
            }
        }
    }

    #[test]
    fn prelude_declares_the_builtins_the_checker_types_itself() {
        let defs = prelude_package_declaration();
        let TypeKind::Interface {
            properties,
            methods,
            index,
            ..
        } = &defs.types["Function"].kind
        else {
            panic!("Function is an interface");
        };
        assert!(methods.is_empty());
        assert_eq!(properties["length"].ty, Type::Number);
        assert!(properties["length"].readonly);
        assert!(index.is_none());

        let TypeKind::Interface { methods, .. } = &defs.types["JSON"].kind else {
            panic!("JSON is an interface");
        };
        assert_eq!(
            methods["parse"].params,
            vec![Param::new("text", Type::String)]
        );
        assert_eq!(methods["parse"].ret, Type::Unknown);
        assert_eq!(
            methods["stringify"].params[0],
            Param::new("value", Type::Unknown)
        );
        assert!(methods["stringify"].params[1].optional);
        assert_eq!(
            methods["stringify"].params[1].ty,
            Type::union(vec![Type::Null, Type::Undefined])
        );
        assert_eq!(
            methods["stringify"].params[2].ty,
            Type::union(vec![
                Type::Number,
                Type::String,
                Type::Null,
                Type::Undefined
            ])
        );
        assert_eq!(methods["stringify"].ret, Type::String);
        assert!(matches!(
            defs.values["JSON"].kind,
            ValueKind::Const {
                ty: Type::InterfaceRef { .. },
                ..
            }
        ));

        let ValueKind::Function {
            params,
            ret,
            type_predicate,
            ..
        } = &defs.values["assert"].kind
        else {
            panic!("assert is a function");
        };
        assert_eq!(params[0], Param::new("condition", Type::Boolean));
        assert!(params[1].optional);
        assert_eq!(params[1].ty, Type::String);
        assert_eq!(*ret, Type::Void);
        assert_eq!(
            *type_predicate,
            Some(crate::TypePredicate {
                parameter_index: 0,
                asserted_type: Type::Unknown,
                kind: crate::PredicateKind::AssertsTruthy,
                subject: crate::PredicateSubject::Parameter,
            })
        );

        let TypeKind::Interface { methods, .. } = &defs.types["BigIntConstructor"].kind else {
            panic!("BigIntConstructor");
        };
        assert_eq!(
            methods["fromString"].params,
            vec![Param::new("value", Type::String)]
        );
        assert_eq!(methods["fromString"].ret, Type::BigInt);

        for name in ["String", "Uint8Array"] {
            let TypeKind::Interface { index, .. } = &defs.types[name].kind else {
                panic!("{name}");
            };
            let index = index.as_ref().unwrap_or_else(|| panic!("{name} index"));
            assert_eq!(index.key.as_ref(), &Type::Number);
            assert_eq!(
                index.value.as_ref(),
                &(if name == "String" {
                    Type::String
                } else {
                    Type::Number
                })
            );
            assert_eq!(index.readonly, name == "String");
        }

        for name in ["RegExpMatchArray", "RegExpExecArray"] {
            let TypeKind::Interface { extends, index, .. } = &defs.types[name].kind else {
                panic!("{name}");
            };
            assert_eq!(
                extends,
                &vec![Type::prelude_interface(
                    "Array".to_string(),
                    vec![Type::regexp_element()]
                )]
            );
            let index = index.as_ref().unwrap_or_else(|| panic!("{name} index"));
            assert_eq!(index.key.as_ref(), &Type::Number);
            assert_eq!(index.value.as_ref(), &Type::String);
            assert!(
                !index.readonly,
                "{name} elements are writable, as in lib.d.ts"
            );
        }

        let (merged, _, _) = super::cached_runtime_package_declarations();
        let merged = &merged[0];
        assert!(merged.values.contains_key("JSON"));
        assert!(merged.values.contains_key("assert"));
        assert!(merged.types.contains_key("Function"));
        let TypeKind::Interface { methods, .. } = &merged.types["BigIntConstructor"].kind else {
            panic!("merged BigIntConstructor");
        };
        assert!(methods.contains_key("fromString"));
    }

    /// TypeScript's own form: the class's name is also a value of an interface
    /// with both signatures. Submilli's error classes need `new`.
    #[test]
    fn prelude_declares_error_classes_as_callable_constructor_values() {
        let defs = prelude_package_declaration();
        for name in [
            "Error",
            "RangeError",
            "TypeError",
            "SyntaxError",
            "URIError",
            "ReferenceError",
        ] {
            let interface = format!("{name}Constructor");
            assert!(matches!(defs.types[name].kind, TypeKind::Class { .. }));
            assert!(
                matches!(
                    &defs.values[name].kind,
                    ValueKind::Const { ty, .. }
                        if *ty == Type::prelude_interface(interface.clone(), vec![])
                ),
                "{name}"
            );
            let TypeKind::Interface {
                call: Some(call),
                construct: Some(construct),
                methods,
                extends,
                dispatch,
                ..
            } = &defs.types[&interface].kind
            else {
                panic!("{interface} has both signatures");
            };
            assert_eq!(*dispatch, crate::Dispatch::Static);
            assert!(methods["isError"].predicate.is_some());
            assert_eq!(extends.is_empty(), name == "Error");
            assert_eq!(construct.params, call.params);
            assert!(call.params.iter().all(|param| param.optional));
            for signature in [call, construct] {
                assert_eq!(signature.ret, Type::prelude_class(name, vec![]));
                // A second signature would make a front end's run-time test of
                // the interface refuse every function.
                assert!(signature.overloads.is_empty());
            }
        }
        for name in [
            "TimeoutError",
            "MissingValueError",
            "QuotaExceededError",
            "PermissionDeniedError",
            "NoAnswerError",
        ] {
            assert!(!defs.values.contains_key(name), "{name}");
        }
    }

    #[test]
    fn prelude_declares_typescript_signatures_for_predicate_overloads_from_flat_assign_and_intersection()
     {
        let defs = prelude_package_declaration();

        // Array#filter, #find, #findLast, #every: predicate overload + plain predicate fallback.
        let TypeKind::Interface { methods, .. } = &defs.types["Array"].kind else {
            panic!("Array is an interface");
        };
        let t = Type::TypeVar("T".into());
        let s = Type::TypeVar("S".into());
        for (name, narrow_ret, plain_ret, has_this_predicate) in [
            (
                "filter",
                Type::Array(Box::new(s.clone())),
                Type::Array(Box::new(t.clone())),
                false,
            ),
            (
                "find",
                Type::union(vec![s.clone(), Type::Undefined]),
                Type::union(vec![t.clone(), Type::Undefined]),
                false,
            ),
            (
                "findLast",
                Type::union(vec![s.clone(), Type::Undefined]),
                Type::union(vec![t.clone(), Type::Undefined]),
                false,
            ),
            ("every", Type::Boolean, Type::Boolean, true),
        ] {
            let sig = &methods[name];
            assert_eq!(sig.generics.names, vec!["S"]);
            assert_eq!(sig.generics.constraints.get("S"), Some(&t));
            assert_eq!(sig.ret, narrow_ret, "Array#{name} primary return");
            match &sig.params[0].ty {
                Type::Function { predicate, ret, .. } => {
                    assert_eq!(ret.as_ref(), &Type::Boolean);
                    let pred = predicate
                        .as_deref()
                        .unwrap_or_else(|| panic!("Array#{name} callback predicate"));
                    assert_eq!(pred.kind, crate::PredicateKind::Guard);
                    assert_eq!(pred.subject, crate::PredicateSubject::Parameter);
                    assert_eq!(pred.parameter_index, 0);
                    assert_eq!(pred.asserted_type, s);
                }
                other => panic!("Array#{name} expected function param, got {other:?}"),
            }
            if has_this_predicate {
                let pred = sig
                    .predicate
                    .as_ref()
                    .expect("Array#every method this-predicate");
                assert_eq!(pred.kind, crate::PredicateKind::Guard);
                assert_eq!(pred.subject, crate::PredicateSubject::This);
                assert_eq!(pred.asserted_type, Type::Array(Box::new(s.clone())));
            } else {
                assert!(sig.predicate.is_none());
            }
            assert_eq!(sig.overloads.len(), 1, "Array#{name} overload count");
            let fallback = &sig.overloads[0];
            assert!(fallback.generics.is_empty());
            assert_eq!(fallback.ret, plain_ret);
            assert!(fallback.predicate.is_none());
            assert!(matches!(
                &fallback.params[0].ty,
                Type::Function {
                    predicate: None,
                    ..
                }
            ));
        }

        // Array#flat: <A, D extends number = 1>.
        let flat = &methods["flat"];
        assert_eq!(flat.generics.names, vec!["A", "D"]);
        assert_eq!(flat.generics.constraints.get("D"), Some(&Type::Number));
        assert_eq!(
            flat.generics.defaults.get("D"),
            Some(&Type::NumberLiteral(crate::types::LiteralF64(1.0)))
        );

        // ArrayConstructor: `new <T>(arrayLength: number): T[]`, then
        // `new <T>(...items: T[]): T[]`, and the same two without `new`.
        let TypeKind::Interface {
            methods,
            call: Some(call),
            construct: Some(construct),
            ..
        } = &defs.types["ArrayConstructor"].kind
        else {
            panic!("ArrayConstructor is an interface with call and construct signatures");
        };
        let t_array = Type::Array(Box::new(t.clone()));
        for member in [construct, call] {
            let signatures = member.signatures().collect::<Vec<_>>();
            assert_eq!(
                signatures
                    .iter()
                    .map(|signature| signature.params.as_slice())
                    .collect::<Vec<_>>(),
                [
                    &[Param::new("arrayLength", Type::Number)][..],
                    &[Param::rest("items", t_array.clone())][..],
                ]
            );
            for signature in &signatures {
                assert_eq!(signature.generics.names, vec!["T"]);
                assert_eq!(signature.ret, t_array);
            }
        }

        // ArrayConstructor#from and #isArray.
        let from = &methods["from"];
        assert_eq!(from.generics.names, vec!["T"]);
        assert_eq!(from.ret, Type::Array(Box::new(t.clone())));
        assert_eq!(from.overloads.len(), 2);
        assert_eq!(from.overloads[0].generics.names, vec!["T", "U"]);
        assert_eq!(
            from.overloads[0].ret,
            Type::Array(Box::new(Type::TypeVar("U".into())))
        );
        assert_eq!(from.overloads[1].generics.names, vec!["T", "U"]);
        assert_eq!(
            from.overloads[1].ret,
            Type::Array(Box::new(Type::union(vec![
                t.clone(),
                Type::TypeVar("U".into()),
            ])))
        );

        let is_array = &methods["isArray"];
        assert!(is_array.generics.is_empty());
        assert_eq!(is_array.params, vec![Param::new("value", Type::Unknown)]);
        assert_eq!(is_array.ret, Type::Boolean);
        assert_eq!(
            is_array.predicate,
            Some(crate::TypePredicate {
                kind: crate::PredicateKind::Guard,
                subject: crate::PredicateSubject::Parameter,
                parameter_index: 0,
                asserted_type: Type::Array(Box::new(Type::Unknown)),
            })
        );

        // Set#intersection: returns Set<T & U>.
        let TypeKind::Class { methods, .. } = &defs.types["Set"].kind else {
            panic!("Set is a class");
        };
        let intersection = &methods["intersection"];
        assert_eq!(intersection.generics.names, vec!["U"]);
        assert_eq!(
            intersection.ret,
            Type::prelude_class(
                "Set",
                vec![Type::intersection(vec![
                    t.clone(),
                    Type::TypeVar("U".into())
                ])],
            )
        );

        // ObjectConstructor#assign: TypeScript's four overloads.
        let TypeKind::Interface { methods, .. } = &defs.types["ObjectConstructor"].kind else {
            panic!("ObjectConstructor is an interface");
        };
        let assign = &methods["assign"];
        let u = Type::TypeVar("U".into());
        let v = Type::TypeVar("V".into());
        let w = Type::TypeVar("W".into());
        assert_eq!(assign.generics.names, vec!["T", "U"]);
        assert_eq!(
            assign.generics.constraints.get("T"),
            Some(&Type::empty_object())
        );
        assert_eq!(assign.ret, Type::intersection(vec![t.clone(), u.clone()]));
        assert_eq!(assign.overloads.len(), 3);
        assert_eq!(assign.overloads[0].generics.names, vec!["T", "U", "V"]);
        assert_eq!(
            assign.overloads[0].ret,
            Type::intersection(vec![t.clone(), u.clone(), v.clone()])
        );
        assert_eq!(assign.overloads[1].generics.names, vec!["T", "U", "V", "W"]);
        assert_eq!(
            assign.overloads[1].ret,
            Type::intersection(vec![t, u, v, w])
        );
        let variadic = &assign.overloads[2];
        assert!(variadic.generics.is_empty());
        assert_eq!(variadic.params.len(), 2);
        assert_eq!(variadic.params[0].ty, Type::NonPrimitive);
        assert!(variadic.params[1].rest);
        assert_eq!(variadic.ret, Type::Unknown);
    }

    #[test]
    fn prelude_declares_typescript_signatures_for_object_enumeration() {
        let docs = crate::packages::render_lib_submilli_d_ts();
        let enumerable = "{ readonly [key: string]: T } | { readonly length: number; readonly [key: number]: T }";
        for signature in [
            format!("values<T>(obj: {enumerable}): T[];"),
            "values(obj: {}): unknown[];".to_string(),
            format!("entries<T>(obj: {enumerable}): [string, T][];"),
            "entries(obj: {}): [string, unknown][];".to_string(),
        ] {
            assert!(docs.contains(&signature), "{signature}");
        }
    }
}
