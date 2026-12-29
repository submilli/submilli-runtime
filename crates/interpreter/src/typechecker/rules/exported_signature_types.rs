use std::collections::{BTreeMap, BTreeSet};

use crate::lower_local_types::{MARKER, display_type_name, is_local_type_name};
use crate::utility_names::Utility;
use crate::{
    Diagnostic, ExportEntry, ExportKind, MangledName, ModulePath, Package, PackageDeclaration,
    Severity, Type, TypeKind, TypeSymbol, TypedAst, ValueKind, ValueSymbol,
};

pub(crate) fn run(
    package_name: &str,
    level: &str,
    surface: &PackageDeclaration,
    exports: &[ExportEntry],
    diagnostics: &mut Vec<Diagnostic>,
) {
    let exported_types = exported_type_mangles(surface.types.values(), exports);
    run_symbols(
        package_name,
        level,
        surface.values.values(),
        surface.types.values(),
        &exported_types,
        diagnostics,
    );
}

/// Checks each module's exported signatures. A type any module of the package
/// exports is public to every module: an importer's callers can import it from
/// where it is declared.
pub(super) fn run_modules(
    package_name: &str,
    level: &str,
    typed_ast: &TypedAst,
    package: &PackageDeclaration,
    root_path: &ModulePath,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let exported_anywhere: BTreeSet<MangledName> = package
        .types
        .values()
        .chain(
            typed_ast
                .internal_modules
                .values()
                .flat_map(|module| module.types.values()),
        )
        .map(|symbol| symbol.mangled_name.clone())
        .chain(
            typed_ast
                .exports
                .iter()
                .filter(|entry| entry.kind == ExportKind::Type)
                .map(|entry| entry.target.clone()),
        )
        .collect();
    let mut modules: Vec<_> = typed_ast
        .internal_modules
        .iter()
        .map(|(path, surface)| (path.clone(), &surface.values, &surface.types))
        .collect();
    modules.push((root_path.clone(), &package.values, &package.types));
    modules.sort_by(|left, right| left.0.cmp(&right.0));
    for (_, values, types) in modules {
        run_symbols(
            package_name,
            level,
            values.values(),
            types.values(),
            &exported_anywhere,
            diagnostics,
        );
    }
}

fn run_symbols<'a>(
    package_name: &str,
    level: &str,
    values: impl Iterator<Item = &'a ValueSymbol> + Clone,
    types: impl Iterator<Item = &'a TypeSymbol> + Clone,
    exported_types: &BTreeSet<MangledName>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for value in values {
        let mut used = BTreeMap::new();
        let (noun, usage) = match &value.kind {
            ValueKind::Function { .. } => {
                for sig in value.kind.function_signatures().unwrap_or_default() {
                    collect_signature_types(
                        package_name,
                        &sig.params,
                        &sig.ret,
                        sig.predicate.as_ref(),
                        &mut used,
                    );
                }
                ("function", "signature")
            }
            ValueKind::Let { ty, .. } | ValueKind::Const { ty, .. } => {
                collect_signature_named_types(package_name, ty, &mut used);
                ("global", "type annotation")
            }
        };

        diagnose_private_types(
            exported_types,
            used,
            ExportUse {
                noun,
                usage,
                exported_name: &value.name,
                span: value.declaration_span,
                level,
            },
            diagnostics,
        );
    }

    for ty in types {
        let mut used = BTreeMap::new();
        match &ty.kind {
            TypeKind::Interface {
                extends,
                methods,
                call,
                construct,
                properties,
                index,
                more_indexes,
                ..
            } => {
                for base in extends {
                    collect_signature_named_types(package_name, base, &mut used);
                }
                for index in crate::stored_index_signatures(index, more_indexes) {
                    collect_signature_named_types(package_name, &index.value, &mut used);
                }
                for method in methods.values().chain(call).chain(construct) {
                    collect_method_types(package_name, method, &mut used);
                }
                for property in properties.values() {
                    collect_signature_named_types(package_name, &property.ty, &mut used);
                }
            }
            TypeKind::Class {
                fields,
                methods,
                statics,
                static_fields,
                static_accessors,
                constructor,
                ..
            } => {
                for field in fields.values().chain(static_fields.values()) {
                    collect_signature_named_types(package_name, &field.ty, &mut used);
                }
                for method in methods.values().chain(statics.values()) {
                    collect_method_types(package_name, method, &mut used);
                }
                for sa in static_accessors {
                    if sa.accessor.private_name() || sa.visibility == crate::Visibility::Private {
                        continue;
                    }
                    match &sa.accessor {
                        crate::AccessorSig::Getter { ret_ty, .. } => {
                            collect_signature_named_types(package_name, ret_ty, &mut used);
                        }
                        crate::AccessorSig::Setter { param, .. } => {
                            collect_signature_named_types(package_name, &param.ty, &mut used);
                        }
                    }
                }
                for param in constructor {
                    collect_signature_named_types(package_name, &param.ty, &mut used);
                }
            }
            TypeKind::Alias { ty, .. } => {
                collect_signature_named_types(package_name, ty, &mut used);
            }
            TypeKind::NumberEnum { .. } | TypeKind::StringEnum { .. } => {}
        }

        diagnose_private_types(
            exported_types,
            used,
            ExportUse {
                noun: "type",
                usage: "definition",
                exported_name: &ty.name,
                span: ty.declaration_span,
                level,
            },
            diagnostics,
        );
    }
}

fn collect_method_types(
    package_name: &str,
    method: &crate::MethodSig,
    out: &mut BTreeMap<MangledName, String>,
) {
    for sig in method.signatures() {
        collect_signature_types(
            package_name,
            &sig.params,
            &sig.ret,
            sig.predicate.as_ref(),
            out,
        );
    }
}

fn collect_signature_types(
    package_name: &str,
    params: &[crate::Param],
    ret: &Type,
    predicate: Option<&crate::TypePredicate>,
    out: &mut BTreeMap<MangledName, String>,
) {
    for param in params {
        collect_signature_named_types(package_name, &param.ty, out);
    }
    collect_signature_named_types(package_name, ret, out);
    if let Some(predicate) = predicate {
        collect_signature_named_types(package_name, &predicate.asserted_type, out);
    }
}

struct ExportUse<'a> {
    noun: &'a str,
    usage: &'a str,
    exported_name: &'a str,
    span: crate::Span,
    level: &'a str,
}

fn diagnose_private_types(
    exported_types: &BTreeSet<MangledName>,
    used: BTreeMap<MangledName, String>,
    export_use: ExportUse<'_>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for (mangled, name) in used {
        if exported_types.contains(&mangled) {
            continue;
        }
        let local = is_local_type_name(&name);
        let name = display_type_name(&name);
        let help = if local {
            format!(
                "`{name}` is declared in a block: move it to the top level of this {} and \
                 export it so callers can name the {}'s {}",
                export_use.level, export_use.noun, export_use.usage,
            )
        } else {
            format!(
                "export `{name}` from this {} so callers can name the {}'s {}",
                export_use.level, export_use.noun, export_use.usage,
            )
        };
        diagnostics.push(Diagnostic {
            severity: Severity::Error,
            span: export_use.span,
            message: format!(
                "exported {} `{}` uses private type `{name}` in its {}",
                export_use.noun, export_use.exported_name, export_use.usage,
            ),
            help: vec![help],
            notes: Vec::new(),
        });
    }
}

fn exported_type_mangles<'a>(
    types: impl Iterator<Item = &'a TypeSymbol> + Clone,
    exports: &[ExportEntry],
) -> BTreeSet<MangledName> {
    let mut out: BTreeSet<MangledName> =
        types.clone().map(|sym| sym.mangled_name.clone()).collect();
    let public_type_mangles: BTreeSet<MangledName> =
        types.map(|sym| sym.mangled_name.clone()).collect();
    out.extend(
        exports
            .iter()
            .filter(|entry| public_type_mangles.contains(&entry.public_name))
            .map(|entry| entry.target.clone()),
    );
    out
}

fn collect_signature_named_types(
    package_name: &str,
    ty: &Type,
    out: &mut BTreeMap<MangledName, String>,
) {
    match ty {
        Type::TemplateLiteral { substitutions, .. } => {
            for inner in substitutions {
                collect_signature_named_types(package_name, inner, out);
            }
        }
        Type::InterfaceRef {
            mangled,
            package,
            name,
            args,
            ..
        }
        | Type::ClassRef {
            mangled,
            package,
            name,
            args,
            ..
        }
        | Type::AliasRef {
            mangled,
            package,
            name,
            args,
            ..
        } => {
            collect_if_package_type(package_name, mangled, package, name, out);
            for arg in args {
                collect_signature_named_types(package_name, arg, out);
            }
        }
        Type::NumberEnum {
            mangled,
            package,
            name,
            ..
        }
        | Type::StringEnum {
            mangled,
            package,
            name,
            ..
        } => {
            collect_if_package_type(package_name, mangled, package, name, out);
        }
        Type::Alias {
            mangled,
            package,
            name,
            args,
            ty,
            ..
        } => {
            collect_if_package_type(package_name, mangled, package, name, out);
            for arg in args {
                collect_signature_named_types(package_name, arg, out);
            }
            collect_signature_named_types(package_name, ty, out);
        }
        Type::Function {
            params,
            ret,
            predicate,
            ..
        } => {
            for param in params {
                collect_signature_named_types(package_name, param, out);
            }
            collect_signature_named_types(package_name, ret, out);
            if let Some(predicate) = predicate {
                collect_signature_named_types(package_name, &predicate.asserted_type, out);
            }
        }
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            for index in crate::stored_index_signatures(index, more_indexes) {
                collect_signature_named_types(package_name, &index.value, out);
            }
            for field in fields.values() {
                collect_signature_named_types(package_name, &field.ty, out);
            }
        }
        Type::Refined { original, ty } => {
            collect_signature_named_types(package_name, original, out);
            collect_signature_named_types(package_name, ty, out);
        }
        Type::Array(elem) | Type::Readonly(elem) | Type::KeyOf(elem) => {
            collect_signature_named_types(package_name, elem, out);
        }
        Type::IndexedAccess { object, index } => {
            collect_signature_named_types(package_name, object, out);
            collect_signature_named_types(package_name, index, out);
        }
        Type::Mapped { .. } | Type::Conditional { .. } | Type::Intersection(_) => {
            crate::type_size::for_each_child(ty, |child| {
                collect_signature_named_types(package_name, child, out);
            });
        }
        Type::Tuple(tuple) => {
            for element in tuple.all_types() {
                collect_signature_named_types(package_name, element, out);
            }
        }
        Type::Union(elements) => {
            for element in elements {
                collect_signature_named_types(package_name, element, out);
            }
        }
        Type::Number
        | Type::NumberLiteral(_)
        | Type::BigInt
        | Type::BigIntLiteral(_)
        | Type::String
        | Type::StringLiteral(_)
        | Type::Uint8Array
        | Type::Boolean
        | Type::BooleanLiteral(_)
        | Type::Null
        | Type::Undefined
        | Type::Void
        | Type::Unknown
        | Type::NonPrimitive
        | Type::Error
        | Type::Never
        | Type::TypeVar(_)
        | Type::GenericParam { .. } => {}
    }
}

fn collect_if_package_type(
    package_name: &str,
    mangled: &MangledName,
    package: &Package,
    name: &str,
    out: &mut BTreeMap<MangledName, String>,
) {
    if package.as_str() == package_name && !is_utility_application_alias(name) {
        out.entry(mangled.clone())
            .or_insert_with(|| name.to_string());
    }
}

/// Whether `name` is the key of the alias a front end declares for a utility
/// type applied inside its own argument's definition: `Partial%u1` for the
/// `Partial<Node>` in `interface Node { kids: Partial<Node>[] }`. It is as public
/// as the utility. A type declared in a block has a number after its marker,
/// or `u` and a number where it is applied inside itself. A block type that is
/// itself named `Partial` and applied inside itself has the same key, so it
/// passes as public too.
fn is_utility_application_alias(name: &str) -> bool {
    let Some((utility, suffix)) = name.split_once(MARKER) else {
        return false;
    };
    let is_application = suffix
        .strip_prefix('u')
        .is_some_and(|number| number.parse::<u32>().is_ok());
    is_application && Utility::ALL.iter().any(|known| known.name() == utility)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        FileId, MethodSig, PackageDeclaration, PredicateKind, PredicateSubject, Span, TypeKind,
        TypePredicate, TypeSymbol, Visibility,
    };

    /// The messages for an exported `count(n)` whose parameter type is a
    /// reference to the package's alias `key`.
    fn messages_for_alias(key: &str) -> Vec<String> {
        let package = "@test/tree";
        let (_, mut defs, _) = super::super::test_util::run_package(
            package,
            &[(
                "lib",
                "export function count(n: number): number { return n; }\n",
            )],
            &[],
        );
        let ValueKind::Function { params, .. } = &mut defs.values.get_mut("count").unwrap().kind
        else {
            panic!("`count` is a function");
        };
        params[0].ty = Type::alias_ref(
            Package(package.into()),
            key,
            crate::mangle::package_symbol(package, key),
            Vec::new(),
        );
        let mut diagnostics = Vec::new();
        run(package, "package", &defs, &[], &mut diagnostics);
        diagnostics.into_iter().map(|diag| diag.message).collect()
    }

    #[test]
    fn a_utility_type_applied_inside_its_own_argument_is_public() {
        assert_eq!(messages_for_alias("Partial%u1"), Vec::<String>::new());
        // A type of a block, and one applied inside itself, stay private.
        for key in ["Local%12", "Local%u1", "Partial%12"] {
            let messages = messages_for_alias(key);
            assert!(
                matches!(messages.as_slice(), [message] if message.contains("uses private type")),
                "{key}: {messages:?}"
            );
        }
    }

    #[test]
    fn diagnoses_private_type_in_exported_class_this_predicate() {
        let mut defs = PackageDeclaration::with_package("@test/tree");
        let private_leaf = Type::ClassRef {
            mangled: crate::mangle::package_symbol("@test/tree", "PrivateLeaf"),
            package: Package("@test/tree".into()),
            name: "PrivateLeaf".into(),
            args: Vec::new(),
        };
        defs.types.insert(
            "Node".into(),
            TypeSymbol {
                name: "Node".into(),
                mangled_name: crate::mangle::package_symbol("@test/tree", "Node"),
                declaration_span: Span::new(FileId(0), 0, 1).unwrap(),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: Default::default(),
                    fields: BTreeMap::new(),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::from([(
                        "isLeaf".into(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: false,
                            generics: Default::default(),
                            params: Vec::new(),
                            ret: Type::Boolean,
                            predicate: Some(TypePredicate {
                                parameter_index: 0,
                                asserted_type: private_leaf,
                                kind: PredicateKind::Guard,
                                subject: PredicateSubject::This,
                            }),
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                            doc: None,
                        },
                    )]),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: Vec::new(),
                    constructor_visibility: Visibility::Public,
                    statics: BTreeMap::new(),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::new(),
                    static_accessors: Vec::new(),
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: false,
            },
        );
        let mut diagnostics = Vec::new();
        run("@test/tree", "package", &defs, &[], &mut diagnostics);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(
            diagnostics[0]
                .message
                .contains("uses private type `PrivateLeaf`"),
            "{diagnostics:?}"
        );
    }
}
