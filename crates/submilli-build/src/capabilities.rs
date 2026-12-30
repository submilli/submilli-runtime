//! Derived package capability schema (`capabilities.yaml`).

use std::collections::{BTreeMap, BTreeSet};

use interpreter::{
    DerivedCapability, DocCapabilityBindingKind, DocCapabilityLiteral, DocComment, MangledName,
    MethodSig, PackageDeclaration, Param, Type, TypeKind, ValueKind, Visibility,
    capability_binding_type, stdlib::capabilities,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySchema {
    pub namespace: String,
    pub provides: Vec<ProvidedCapability>,
    pub requires: Vec<RequiredCapability>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProvidedCapability {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub fields: BTreeMap<String, ProvidedField>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProvidedField {
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RequiredCapability {
    pub capability: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
}

/// `dependencies` are the packages `declaration` was compiled against; a
/// binding path can read through a type one of them declares.
pub fn derive_capability_schema(
    declaration: &PackageDeclaration,
    dependencies: &[&PackageDeclaration],
    requires: &[DerivedCapability],
) -> CapabilitySchema {
    let provides = provided_capabilities(declaration, dependencies);

    let mut seen_requires = BTreeSet::new();
    let mut requires = requires
        .iter()
        .filter_map(|required| {
            let entry = RequiredCapability {
                capability: required.capability.clone(),
                filter: required.filter.clone(),
            };
            seen_requires.insert(entry.clone()).then_some(entry)
        })
        .collect::<Vec<_>>();
    requires.sort();

    CapabilitySchema {
        namespace: namespace_from_package(&declaration.package_name),
        provides,
        requires,
    }
}

/// One entry per capability *name*. Several callables typically provide the
/// same capability (`read`/`readJson`/`downloadRead` all provide `jina.ai/read`),
/// so entries merge: fields union across providers, and the description comes
/// from the provider with the fewest tags, the first in [`providers`] order
/// among equals, since a callable that needs more than this capability
/// describes more than it. A standard-library capability a callable also needs
/// (`fs.write` for `downloadRead`) is provided only when the package reports
/// fields for it the runtime does not, which a blueprint can then filter on.
fn provided_capabilities(
    declaration: &PackageDeclaration,
    dependencies: &[&PackageDeclaration],
) -> Vec<ProvidedCapability> {
    let mut merged: BTreeMap<String, ProvidedCapability> = BTreeMap::new();
    // The tag count of the provider each description came from.
    let mut described_by: BTreeMap<String, usize> = BTreeMap::new();
    for Provider { params, doc } in providers(declaration) {
        let param_descriptions = doc
            .params
            .iter()
            .map(|param| (param.name.as_str(), param.description.as_str()))
            .collect::<BTreeMap<_, _>>();
        for cap in &doc.capabilities {
            let entry =
                merged
                    .entry(cap.capability.clone())
                    .or_insert_with(|| ProvidedCapability {
                        name: cap.capability.clone(),
                        description: None,
                        fields: BTreeMap::new(),
                    });
            let tags = doc.capabilities.len();
            if let Some(summary) = non_empty(doc.summary.as_str())
                && described_by
                    .get(&cap.capability)
                    .is_none_or(|&described| tags < described)
            {
                entry.description = Some(summary.to_string());
                described_by.insert(cap.capability.clone(), tags);
            }
            for binding in &cap.bindings {
                let description = binding_description(&binding.kind, &param_descriptions);
                let field = entry
                    .fields
                    .entry(binding.field.clone())
                    .or_insert_with(|| ProvidedField {
                        ty: binding_type(&binding.kind, params, declaration, dependencies),
                        description: None,
                    });
                if field.description.is_none() {
                    field.description = description;
                }
            }
        }
    }
    merged.into_values().filter(reports_own_fields).collect()
}

/// Whether `provided` is the package's: a capability it defines, or a
/// standard-library one it reports fields for that the runtime does not.
fn reports_own_fields(provided: &ProvidedCapability) -> bool {
    let Some(cataloged) = capabilities::find_any(&provided.name) else {
        return true;
    };
    provided
        .fields
        .keys()
        .any(|field| !cataloged.field_names().any(|known| known == field))
}

/// A documented callable a caller of the package can reach.
struct Provider<'a> {
    params: &'a [Param],
    doc: &'a DocComment,
}

/// Exported functions in name order, then each exported class in name order:
/// its public statics, then the public instance methods it declares or
/// inherits from a class of this package. A type-only export has no value to
/// call, so a type-only function and a type-only class's statics are left out.
fn providers(declaration: &PackageDeclaration) -> Vec<Provider<'_>> {
    let functions = declaration
        .values
        .values()
        .filter(|value| !value.type_only)
        .filter_map(|value| {
            let ValueKind::Function { params, doc, .. } = &value.kind else {
                return None;
            };
            doc.as_ref().map(|doc| Provider { params, doc })
        });
    let mut providers: Vec<_> = functions.collect();
    let by_mangled = interpreter::packages::type_symbols_by_mangled(declaration, true);
    for class in declaration.types.values() {
        if !matches!(class.kind, TypeKind::Class { .. }) {
            continue;
        }
        if !class.type_only {
            providers.extend(static_members(class, &by_mangled));
        }
        providers.extend(instance_methods(declaration, &class.mangled_name));
    }
    providers
}

/// The public/protected static methods and static accessors of `class` and of
/// each ancestor this package declares, nearest first, skipping shadowed members.
fn static_members<'a>(
    class: &'a interpreter::TypeSymbol,
    by_mangled: &BTreeMap<&'a str, &'a interpreter::TypeSymbol>,
) -> Vec<Provider<'a>> {
    let mut providers = Vec::new();
    interpreter::packages::walk_unshadowed_statics(class, by_mangled, |_, member| match member {
        interpreter::packages::StaticMember::Method(_, method) => {
            if let Some(doc) = method.doc.as_ref() {
                providers.push(Provider {
                    params: &method.params,
                    doc,
                });
            }
        }
        interpreter::packages::StaticMember::Accessor(sa) => {
            if let Some(doc) = sa.doc.as_ref() {
                let params: &[Param] = match &sa.accessor {
                    interpreter::AccessorSig::Getter { .. } => &[],
                    interpreter::AccessorSig::Setter { param, .. } => std::slice::from_ref(param),
                };
                providers.push(Provider { params, doc });
            }
        }
    });
    providers
}

/// The public instance methods of `class` and of each ancestor this package
/// declares, nearest first. An ancestor from another package provides its own
/// capabilities.
fn instance_methods<'a>(
    declaration: &'a PackageDeclaration,
    class: &MangledName,
) -> Vec<Provider<'a>> {
    let mut providers = Vec::new();
    let mut current = declaration.type_symbol(class);
    // Each step visits another class, so a longer walk has met a cycle.
    let max_steps = declaration
        .runtime_types
        .len()
        .saturating_add(declaration.types.len());
    for _ in 0..=max_steps {
        let Some(TypeKind::Class {
            methods,
            method_visibility,
            extends,
            ..
        }) = current.map(|symbol| &symbol.kind)
        else {
            break;
        };
        providers.extend(public_members(methods, method_visibility));
        current = extends
            .as_ref()
            .and_then(|extends| declaration.type_symbol(&extends.parent));
    }
    providers
}

fn public_members<'a>(
    members: &'a BTreeMap<String, MethodSig>,
    visibility: &'a BTreeMap<String, Visibility>,
) -> impl Iterator<Item = Provider<'a>> {
    members
        .iter()
        .filter(|(name, _)| visibility.get(*name) != Some(&Visibility::Private))
        .filter_map(|(_, method)| {
            method.doc.as_ref().map(|doc| Provider {
                params: &method.params,
                doc,
            })
        })
}

fn binding_description(
    kind: &DocCapabilityBindingKind,
    param_descriptions: &BTreeMap<&str, &str>,
) -> Option<String> {
    let DocCapabilityBindingKind::Parameter { param, .. } = kind else {
        return None;
    };
    param_descriptions
        .get(param.as_str())
        .and_then(|description| non_empty(description).map(str::to_string))
}

fn binding_type(
    kind: &DocCapabilityBindingKind,
    params: &[Param],
    declaration: &PackageDeclaration,
    dependencies: &[&PackageDeclaration],
) -> String {
    match kind {
        DocCapabilityBindingKind::Parameter { param, path, .. } => params
            .iter()
            .find(|candidate| candidate.name == *param)
            .and_then(|param| capability_binding_type(declaration, dependencies, &param.ty, path))
            .map_or_else(|| "unknown".to_string(), |ty| field_type(&ty)),
        DocCapabilityBindingKind::Type { name, .. } => name.clone(),
        DocCapabilityBindingKind::Literal { value, .. } => literal_type(value).to_string(),
    }
}

/// Strips type aliases so a policy filter sees the underlying primitive (e.g.
/// `string`) rather than an alias label it can't match against.
fn field_type(ty: &Type) -> String {
    ty.peel().to_string()
}

fn literal_type(value: &DocCapabilityLiteral) -> &'static str {
    match value {
        DocCapabilityLiteral::String(_) => "string",
        DocCapabilityLiteral::Number(_) => "number",
        DocCapabilityLiteral::Boolean(_) => "boolean",
        DocCapabilityLiteral::Null => "null",
    }
}

fn non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn namespace_from_package(package_name: &str) -> String {
    package_name
        .strip_prefix('@')
        .and_then(|rest| rest.split_once('/').map(|(scope, _)| scope.to_string()))
        .unwrap_or_else(|| package_name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use interpreter::{FileId, Package, Span, ValueSymbol, doc, mangle};

    #[test]
    fn schema_derives_provides_from_doc_capabilities() {
        let mut declaration = PackageDeclaration::with_package("@stripe/sdk");
        declaration.values.insert(
            "charge".to_string(),
            ValueSymbol {
                name: "charge".to_string(),
                mangled_name: mangle::package_symbol("@stripe/sdk", "charge"),
                declaration_span: Span::new(FileId(0), 0, 1).unwrap(),
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: Default::default(),
                    params: vec![
                        Param::new("amount", Type::Number),
                        Param::new("currency", Type::String),
                    ],
                    ret: Type::Void,
                    type_predicate: None,
                    doc: doc(
                        FileId(0),
                        "/** Charge a customer.\n * @param amount Amount in cents.\n * @capability stripe.com/charge { amount, currency }\n */",
                    ),
                },
                type_only: false,
            },
        );

        let schema = derive_capability_schema(&declaration, &[], &[]);

        assert_eq!(schema.namespace, "stripe");
        assert_eq!(schema.provides.len(), 1);
        assert_eq!(schema.provides[0].name, "stripe.com/charge");
        assert_eq!(schema.provides[0].fields["amount"].ty, "number");
        assert_eq!(
            schema.provides[0].fields["amount"].description.as_deref(),
            Some("Amount in cents.")
        );
    }

    #[test]
    fn same_capability_across_functions_merges_into_one_entry() {
        let mut declaration = PackageDeclaration::with_package("@jina/reader");
        for (func, comment) in [
            (
                "read",
                "/** Read a URL as markdown.\n * @param host Target host.\n * @capability jina.ai/read { host }\n */",
            ),
            (
                "readJson",
                "/** Read a URL as JSON.\n * @param host Target host.\n * @capability jina.ai/read { host, format }\n */",
            ),
        ] {
            declaration.values.insert(
                func.to_string(),
                ValueSymbol {
                    name: func.to_string(),
                    mangled_name: mangle::package_symbol("@jina/reader", func),
                    declaration_span: Span::new(FileId(0), 0, 1).unwrap(),
                    kind: ValueKind::Function {
                        overloads: Vec::new(),
                        generics: Default::default(),
                        params: vec![
                            Param::new("host", Type::String),
                            Param::new("format", Type::String),
                        ],
                        ret: Type::Void,
                        type_predicate: None,
                        doc: doc(FileId(0), comment),
                    },
                    type_only: false,
                },
            );
        }

        let schema = derive_capability_schema(&declaration, &[], &[]);

        assert_eq!(schema.provides.len(), 1);
        let cap = &schema.provides[0];
        assert_eq!(cap.name, "jina.ai/read");
        // First providing function in name order supplies the description…
        assert_eq!(cap.description.as_deref(), Some("Read a URL as markdown."));
        // …and the fields are the union across providers.
        assert_eq!(
            cap.fields.keys().collect::<Vec<_>>(),
            ["format", "host"],
            "got {:?}",
            cap.fields
        );
    }

    #[test]
    fn provides_strips_type_aliases_to_underlying_primitive() {
        // A param typed as `type IssueId = string` must surface as `string` — a
        // policy filter can't match against an alias label.
        let id_alias = Type::alias_ty(
            Package::user(),
            "IssueId",
            mangle::package_symbol("@pied-piper/sdk", "IssueId"),
            Vec::new(),
            Box::new(Type::String),
        );
        let mut declaration = PackageDeclaration::with_package("@pied-piper/sdk");
        declaration.values.insert(
            "getIssue".to_string(),
            ValueSymbol {
                name: "getIssue".to_string(),
                mangled_name: mangle::package_symbol("@pied-piper/sdk", "getIssue"),
                declaration_span: Span::new(FileId(0), 0, 1).unwrap(),
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: Default::default(),
                    params: vec![Param::new("id", id_alias)],
                    ret: Type::Void,
                    type_predicate: None,
                    doc: doc(
                        FileId(0),
                        "/** Get an issue.\n * @capability pied-piper.example/getIssue { id }\n */",
                    ),
                },
                type_only: false,
            },
        );

        let schema = derive_capability_schema(&declaration, &[], &[]);
        assert_eq!(schema.provides[0].fields["id"].ty, "string");

        // `export type { getIssue }`: no caller can reach it.
        declaration.values.get_mut("getIssue").unwrap().type_only = true;
        let schema = derive_capability_schema(&declaration, &[], &[]);
        assert!(schema.provides.is_empty(), "{:?}", schema.provides);
    }

    #[test]
    fn provides_preserves_explicit_array_type() {
        let mut declaration = PackageDeclaration::with_package("@pied-piper/mail");
        declaration.values.insert(
            "send".to_string(),
            ValueSymbol {
                name: "send".to_string(),
                mangled_name: mangle::package_symbol("@pied-piper/mail", "send"),
                declaration_span: Span::new(FileId(0), 0, 1).unwrap(),
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: Default::default(),
                    params: vec![Param::new("input", Type::Unknown)],
                    ret: Type::Void,
                    type_predicate: None,
                    doc: doc(
                        FileId(0),
                        "/** Send mail.\n * @capability pied-piper.example/send { recipients: string[] }\n */",
                    ),
                },
                type_only: false,
            },
        );

        let schema = derive_capability_schema(&declaration, &[], &[]);
        assert_eq!(schema.provides[0].fields["recipients"].ty, "string[]");
    }

    #[test]
    fn the_narrowest_provider_describes_and_runtime_fields_are_not_provided() {
        let mut declaration = PackageDeclaration::with_package("@jina/reader");
        for (func, comment) in [
            (
                "downloadRead",
                "/** Read a URL into a file.\n * @capability jina.ai/read { host }\n * @capability fs.write { path }\n */",
            ),
            (
                "read",
                "/** Read a URL as markdown.\n * @capability jina.ai/read { host }\n */",
            ),
            (
                "save",
                "/** Save a page for a purpose.\n * @capability fs.write { path, purpose }\n */",
            ),
        ] {
            declaration.values.insert(
                func.to_string(),
                ValueSymbol {
                    name: func.to_string(),
                    mangled_name: mangle::package_symbol("@jina/reader", func),
                    declaration_span: Span::new(FileId(0), 0, 1).unwrap(),
                    kind: ValueKind::Function {
                        overloads: Vec::new(),
                        generics: Default::default(),
                        params: vec![
                            Param::new("host", Type::String),
                            Param::new("path", Type::String),
                            Param::new("purpose", Type::String),
                        ],
                        ret: Type::Void,
                        type_predicate: None,
                        doc: doc(FileId(0), comment),
                    },
                    type_only: false,
                },
            );
        }

        let schema = derive_capability_schema(&declaration, &[], &[]);

        // `downloadRead` reports only the runtime's `fs.write` fields, but
        // `save` adds `purpose`, which a blueprint can filter on.
        let names = schema
            .provides
            .iter()
            .map(|cap| cap.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["fs.write", "jina.ai/read"]);
        assert_eq!(
            schema.provides[1].description.as_deref(),
            Some("Read a URL as markdown.")
        );
    }

    #[test]
    fn provides_includes_public_static_accessors_only() {
        let mut declaration = PackageDeclaration::with_package("@pied-piper/store");
        let class_mangled = mangle::package_symbol("@pied-piper/store", "Store");
        declaration.types.insert(
            "Store".to_string(),
            interpreter::TypeSymbol {
                name: "Store".to_string(),
                mangled_name: class_mangled.clone(),
                declaration_span: Span::new(FileId(0), 0, 1).unwrap(),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: Default::default(),
                    fields: BTreeMap::new(),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::new(),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: Vec::new(),
                    constructor_visibility: Visibility::Public,
                    statics: BTreeMap::new(),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::new(),
                    static_accessors: vec![
                        interpreter::StaticAccessorSig {
                            accessor: interpreter::AccessorSig::Getter {
                                name: "current".to_string(),
                                ret_ty: Type::String,
                                private_name: false,
                                abstract_member: false,
                            },
                            function: mangle::extend(
                                &mangle::static_member(&class_mangled, "current"),
                                "<get>",
                            ),
                            visibility: Visibility::Public,
                            inherited_from: None,
                            reads_this: false,
                            doc: doc(
                                FileId(0),
                                "/** Read current.\n * @capability store.read\n */",
                            ),
                        },
                        interpreter::StaticAccessorSig {
                            accessor: interpreter::AccessorSig::Setter {
                                name: "target".to_string(),
                                param: Param::new("target", Type::String),
                                private_name: false,
                                abstract_member: false,
                            },
                            function: mangle::extend(
                                &mangle::static_member(&class_mangled, "target"),
                                "<set>",
                            ),
                            visibility: Visibility::Protected,
                            inherited_from: None,
                            reads_this: false,
                            doc: doc(
                                FileId(0),
                                "/** Set target.\n * @capability store.write { target }\n */",
                            ),
                        },
                        interpreter::StaticAccessorSig {
                            accessor: interpreter::AccessorSig::Getter {
                                name: "hidden".to_string(),
                                ret_ty: Type::String,
                                private_name: false,
                                abstract_member: false,
                            },
                            function: mangle::extend(
                                &mangle::static_member(&class_mangled, "hidden"),
                                "<get>",
                            ),
                            visibility: Visibility::Private,
                            inherited_from: None,
                            reads_this: false,
                            doc: doc(FileId(0), "/** Private.\n * @capability store.secret\n */"),
                        },
                    ],
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: false,
            },
        );

        let schema = derive_capability_schema(&declaration, &[], &[]);
        let names: Vec<_> = schema
            .provides
            .iter()
            .map(|cap| cap.name.as_str())
            .collect();
        assert_eq!(names, ["store.read", "store.write"]);
        assert_eq!(schema.provides[1].fields["target"].ty, "string");
    }

    #[test]
    fn type_only_class_omits_statics_from_provided_capabilities_but_keeps_instance_methods() {
        use interpreter::{GenericParameters, TypeSymbol};

        let mut declaration = PackageDeclaration::with_package("@acme/sdk");
        let handle_mangled = mangle::package_symbol("@acme/sdk", "Handle");
        declaration.types.insert(
            "Handle".to_string(),
            TypeSymbol {
                name: "Handle".to_string(),
                mangled_name: handle_mangled.clone(),
                declaration_span: Span::new(FileId(0), 0, 1).unwrap(),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: GenericParameters::default(),
                    fields: BTreeMap::new(),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::from([(
                        "read".to_string(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: false,
                            generics: GenericParameters::default(),
                            params: Vec::new(),
                            ret: Type::String,
                            predicate: None,
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                            doc: doc(FileId(0), "/** @capability acme.test/instance_read */"),
                        },
                    )]),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: Vec::new(),
                    constructor_visibility: Visibility::Public,
                    statics: BTreeMap::from([(
                        "open".to_string(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: false,
                            generics: GenericParameters::default(),
                            params: Vec::new(),
                            ret: Type::Void,
                            predicate: None,
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                            doc: doc(FileId(0), "/** @capability acme.test/static_only */"),
                        },
                    )]),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::new(),
                    static_accessors: vec![
                        interpreter::StaticAccessorSig {
                            accessor: interpreter::AccessorSig::Getter {
                                name: "current".to_string(),
                                ret_ty: Type::String,
                                private_name: false,
                                abstract_member: false,
                            },
                            function: mangle::extend(
                                &mangle::static_member(&handle_mangled, "current"),
                                "<get>",
                            ),
                            visibility: Visibility::Public,
                            inherited_from: None,
                            reads_this: false,
                            doc: doc(FileId(0), "/** @capability acme.test/static_accessor */"),
                        },
                        interpreter::StaticAccessorSig {
                            accessor: interpreter::AccessorSig::Setter {
                                name: "target".to_string(),
                                param: Param::new("target", Type::String),
                                private_name: false,
                                abstract_member: false,
                            },
                            function: mangle::extend(
                                &mangle::static_member(&handle_mangled, "target"),
                                "<set>",
                            ),
                            visibility: Visibility::Protected,
                            inherited_from: None,
                            reads_this: false,
                            doc: doc(FileId(0), "/** @capability acme.test/static_protected */"),
                        },
                        interpreter::StaticAccessorSig {
                            accessor: interpreter::AccessorSig::Getter {
                                name: "secret".to_string(),
                                ret_ty: Type::String,
                                private_name: false,
                                abstract_member: false,
                            },
                            function: mangle::extend(
                                &mangle::static_member(&handle_mangled, "secret"),
                                "<get>",
                            ),
                            visibility: Visibility::Private,
                            inherited_from: None,
                            reads_this: false,
                            doc: doc(FileId(0), "/** @capability acme.test/static_private */"),
                        },
                    ],
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: true,
            },
        );

        let schema = derive_capability_schema(&declaration, &[], &[]);
        let names: Vec<&str> = schema
            .provides
            .iter()
            .map(|cap| cap.name.as_str())
            .collect();
        assert_eq!(names, ["acme.test/instance_read"]);

        // A value-exported subclass of a type-only base exposes inherited unshadowed
        // public/protected static methods and static accessors, but not private or shadowed ones.
        let sub_mangled = mangle::package_symbol("@acme/sdk", "SubHandle");
        declaration.types.insert(
            "SubHandle".to_string(),
            TypeSymbol {
                name: "SubHandle".to_string(),
                mangled_name: sub_mangled,
                declaration_span: Span::new(FileId(0), 0, 1).unwrap(),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: GenericParameters::default(),
                    fields: BTreeMap::new(),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::new(),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: Vec::new(),
                    constructor_visibility: Visibility::Public,
                    statics: BTreeMap::from([(
                        "open".to_string(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: false,
                            generics: GenericParameters::default(),
                            params: Vec::new(),
                            ret: Type::Void,
                            predicate: None,
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                            doc: None,
                        },
                    )]),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::new(),
                    static_accessors: Vec::new(),
                    extends: Some(interpreter::ClassExtends::plain(handle_mangled)),
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: false,
            },
        );
        let inherited = derive_capability_schema(&declaration, &[], &[]);
        let inherited_names: Vec<&str> = inherited
            .provides
            .iter()
            .map(|cap| cap.name.as_str())
            .collect();
        assert_eq!(
            inherited_names,
            [
                "acme.test/instance_read",
                "acme.test/static_accessor",
                "acme.test/static_protected",
            ]
        );

        // Declaring only `static get target()` on `SubHandle` shadows `Handle`'s
        // `static set target(v)` (matching JS/TS property descriptor inheritance).
        if let TypeKind::Class {
            static_accessors, ..
        } = &mut declaration.types.get_mut("SubHandle").unwrap().kind
        {
            static_accessors.push(interpreter::StaticAccessorSig {
                accessor: interpreter::AccessorSig::Getter {
                    name: "target".to_string(),
                    ret_ty: Type::String,
                    private_name: false,
                    abstract_member: false,
                },
                function: mangle::extend(
                    &mangle::static_member(
                        &mangle::package_symbol("@acme/sdk", "SubHandle"),
                        "target",
                    ),
                    "<get>",
                ),
                visibility: Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: None,
            });
        }
        let shadowed = derive_capability_schema(&declaration, &[], &[]);
        let shadowed_names: Vec<&str> = shadowed
            .provides
            .iter()
            .map(|cap| cap.name.as_str())
            .collect();
        assert_eq!(
            shadowed_names,
            ["acme.test/instance_read", "acme.test/static_accessor"]
        );
    }
}
