//! Documentation as one reader can use it: the callables whose capabilities
//! the reader may hold, the types those callables still reach, and the
//! Markdown regions whose conditions hold.
//!
//! The engine does not know the policy. An embedder answers through
//! [`DocAvailability`], and [`Unscoped`] answers for an author reading
//! everything. A projection is a copy for documentation: the declaration a
//! program compiles against is never changed.

use std::collections::{BTreeMap, BTreeSet};

use crate::doc_directives::{DirectiveError, parse_doc_directives};
use crate::stdlib::capabilities;
use crate::{
    DocCapability, DocCapabilityBindingKind, DocCapabilityLiteral, DocComment, MethodSig,
    NamespaceSymbol, PackageDeclaration, TypeKind, TypeSymbol, ValueKind, ValueSymbol,
};

/// Whether a reader could use a capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// No call can proceed.
    Denied,
    /// Some call could proceed. `notes` say what limits it, such as a filter
    /// or a person's approval, as sentences documentation shows the reader.
    Available { notes: Vec<String> },
}

impl Availability {
    /// Available with nothing to note.
    pub const OPEN: Self = Availability::Available { notes: Vec::new() };

    pub fn is_available(&self) -> bool {
        matches!(self, Availability::Available { .. })
    }
}

/// The reader's side of documentation: which capabilities it could use.
pub trait DocAvailability {
    /// A capability a callable's `@capability` tag names. [`known_context`]
    /// gives the context the tag's literal bindings fix ahead of the call.
    fn tag(&self, tag: &DocCapability) -> Availability;

    /// A capability a Markdown region names, with nothing known of the call.
    fn capability(&self, name: &str) -> Availability;
}

/// Everything available: documentation as its author reads it.
pub struct Unscoped;

impl DocAvailability for Unscoped {
    fn tag(&self, _tag: &DocCapability) -> Availability {
        Availability::OPEN
    }

    fn capability(&self, _name: &str) -> Availability {
        Availability::OPEN
    }
}

/// The context fields a tag's literal bindings fix, in the form the runtime
/// checks them. A literal the runtime would refuse, a relative path, which
/// the runtime resolves against the session's working directory, or a number
/// that does not parse, is left out, which leaves the field unknown.
pub fn known_context(tag: &DocCapability) -> serde_json::Value {
    let catalogued = capabilities::find_any(&tag.capability);
    let mut fields = serde_json::Map::new();
    for binding in &tag.bindings {
        let DocCapabilityBindingKind::Literal { value, .. } = &binding.kind else {
            continue;
        };
        let value = match value {
            DocCapabilityLiteral::String(text) => {
                let normalization = catalogued
                    .and_then(|capability| {
                        capability
                            .filter_fields
                            .iter()
                            .find(|field| field.name == binding.field)
                    })
                    .map_or(capabilities::FieldNormalization::Verbatim, |field| {
                        field.normalization
                    });
                if normalization == capabilities::FieldNormalization::VfsPath
                    && !text.starts_with('/')
                {
                    continue;
                }
                match normalization.apply(text) {
                    Ok(text) => serde_json::Value::String(text),
                    Err(_) => continue,
                }
            }
            DocCapabilityLiteral::Number(number) => {
                let Some(number) = number
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                else {
                    continue;
                };
                serde_json::Value::Number(number)
            }
            DocCapabilityLiteral::Boolean(value) => serde_json::Value::Bool(*value),
            DocCapabilityLiteral::Null => serde_json::Value::Null,
        };
        fields.insert(binding.field.clone(), value);
    }
    serde_json::Value::Object(fields)
}

/// A declaration narrowed to what a reader can use.
#[derive(Debug, Clone)]
pub struct Projection {
    /// The callables the reader could call, each tagged one's documentation
    /// noting what limits it, and the types they reach.
    pub declaration: PackageDeclaration,
    /// Whether the package is worth showing: some callable that needs a
    /// capability is left, or none ever needed one, as in a package of pure
    /// helpers or only types. The ungated helpers of a package whose every
    /// gated callable was removed, such as its working directory, do not count.
    pub usable: bool,
}

/// Narrow `defs` to what `availability` allows. A callable stays when every
/// capability its tags name is available, since a call checks each of them.
/// A type stays when a remaining callable reaches it, or when no callable
/// ever did, as with a type a package exports on its own.
pub fn project_declaration(
    defs: &PackageDeclaration,
    availability: &dyn DocAvailability,
) -> Projection {
    let mut declaration = defs.clone();
    let callable_statics = CallableStatics::collect(defs);
    let mut gated = Gated::default();
    let mut non_callable_gated = Gated::default();
    retain_values(
        &mut declaration.values,
        availability,
        &mut gated,
        &mut non_callable_gated,
    );
    for symbol in declaration.types.values_mut() {
        retain_members(
            symbol,
            availability,
            &callable_statics,
            &mut gated,
            &mut non_callable_gated,
        );
    }
    let mut pending: Vec<&mut NamespaceSymbol> = declaration.namespaces.values_mut().collect();
    while let Some(namespace) = pending.pop() {
        retain_values(
            &mut namespace.values,
            availability,
            &mut gated,
            &mut non_callable_gated,
        );
        for symbol in namespace.types.values_mut() {
            retain_members(
                symbol,
                availability,
                &callable_statics,
                &mut gated,
                &mut non_callable_gated,
            );
        }
        pending.extend(namespace.namespaces.values_mut());
    }
    if gated.removed > 0 || non_callable_gated.removed > 0 {
        drop_unreached_types(defs, &mut declaration);
    }
    Projection {
        declaration,
        usable: gated.kept > 0 || gated.removed == 0,
    }
}

/// `markdown` with the regions whose conditions fail removed, or the
/// directives that make it malformed.
pub fn scoped_documentation(
    markdown: &str,
    availability: &dyn DocAvailability,
) -> Result<String, Vec<DirectiveError>> {
    let document = parse_doc_directives(markdown)?;
    Ok(document
        .render(&|condition| condition.holds(|name| availability.capability(name).is_available())))
}

/// How many callables that need a capability a projection kept and removed.
#[derive(Default)]
struct Gated {
    kept: usize,
    removed: usize,
}

fn retain_values(
    values: &mut BTreeMap<String, ValueSymbol>,
    availability: &dyn DocAvailability,
    gated: &mut Gated,
    non_callable_gated: &mut Gated,
) {
    values.retain(|_, symbol| match &mut symbol.kind {
        ValueKind::Function { doc, .. } => {
            let target = if symbol.type_only {
                &mut *non_callable_gated
            } else {
                &mut *gated
            };
            keep_callable(doc, availability, target)
        }
        ValueKind::Let { .. } | ValueKind::Const { .. } => true,
    });
}

/// Static methods and static accessors reachable as values through at least
/// one non-`type_only` class (directly or via unshadowed local inheritance).
#[derive(Default)]
struct CallableStatics<'a> {
    methods: BTreeSet<(&'a str, &'a str)>,
    accessors: BTreeSet<(&'a str, &'a str, bool)>,
}

impl<'a> CallableStatics<'a> {
    fn collect(declaration: &'a PackageDeclaration) -> Self {
        let by_mangled = crate::packages::type_symbols_by_mangled(declaration, true);
        let mut out = Self::default();
        for symbol in crate::packages::all_exported_types(declaration) {
            if symbol.type_only || !matches!(symbol.kind, TypeKind::Class { .. }) {
                continue;
            }
            crate::packages::walk_unshadowed_statics(symbol, &by_mangled, |owner, member| {
                match member {
                    crate::packages::StaticMember::Method(name, _) => {
                        out.methods.insert((owner.mangled_name.as_str(), name));
                    }
                    crate::packages::StaticMember::Accessor(accessor) => {
                        out.accessors.insert((
                            owner.mangled_name.as_str(),
                            accessor.accessor.name(),
                            is_setter(&accessor.accessor),
                        ));
                    }
                }
            });
        }
        out
    }

    fn has_method(&self, mangled: &str, name: &str) -> bool {
        let methods: &BTreeSet<(&str, &str)> = &self.methods;
        methods.contains(&(mangled, name))
    }

    fn has_accessor(&self, mangled: &str, name: &str, is_setter: bool) -> bool {
        let accessors: &BTreeSet<(&str, &str, bool)> = &self.accessors;
        accessors.contains(&(mangled, name, is_setter))
    }
}

fn retain_members(
    symbol: &mut TypeSymbol,
    availability: &dyn DocAvailability,
    callable_statics: &CallableStatics<'_>,
    gated: &mut Gated,
    non_callable_gated: &mut Gated,
) {
    let mangled = symbol.mangled_name.as_str();
    match &mut symbol.kind {
        TypeKind::Interface { methods, .. } => retain_methods(methods, availability, gated),
        TypeKind::Class {
            methods,
            method_visibility,
            statics,
            static_visibility,
            static_accessors,
            ..
        } => {
            retain_methods(methods, availability, gated);
            method_visibility.retain(|name, _| methods.contains_key(name));
            statics.retain(|name, method| {
                if method.private_name
                    || static_visibility.get(name) == Some(&crate::Visibility::Private)
                {
                    return true;
                }
                let target: &mut Gated =
                    if !symbol.type_only || callable_statics.has_method(mangled, name) {
                        &mut *gated
                    } else {
                        &mut *non_callable_gated
                    };
                keep_callable(&mut method.doc, availability, target)
            });
            static_visibility.retain(|name, _| statics.contains_key(name));
            static_accessors.retain_mut(|accessor| {
                if accessor.accessor.private_name()
                    || accessor.visibility == crate::Visibility::Private
                {
                    return true;
                }
                let target: &mut Gated = if !symbol.type_only
                    || callable_statics.has_accessor(
                        mangled,
                        accessor.accessor.name(),
                        is_setter(&accessor.accessor),
                    ) {
                    &mut *gated
                } else {
                    &mut *non_callable_gated
                };
                keep_callable(&mut accessor.doc, availability, target)
            });
        }
        TypeKind::NumberEnum { .. } | TypeKind::StringEnum { .. } | TypeKind::Alias { .. } => {}
    }
}

fn retain_methods(
    methods: &mut BTreeMap<String, MethodSig>,
    availability: &dyn DocAvailability,
    gated: &mut Gated,
) {
    methods.retain(|_, method| keep_callable(&mut method.doc, availability, gated));
}

/// Whether a callable with `doc` stays, adding to its summary what limits it.
fn keep_callable(
    doc: &mut Option<DocComment>,
    availability: &dyn DocAvailability,
    gated: &mut Gated,
) -> bool {
    let Some(doc) = doc.as_mut().filter(|doc| !doc.capabilities.is_empty()) else {
        return true;
    };
    let mut notes: Vec<String> = Vec::new();
    for tag in &doc.capabilities {
        match availability.tag(tag) {
            Availability::Denied => {
                gated.removed = gated.removed.saturating_add(1);
                return false;
            }
            Availability::Available { notes: tag_notes } => {
                for note in tag_notes {
                    if !notes.contains(&note) {
                        notes.push(note);
                    }
                }
            }
        }
    }
    for note in notes {
        if !doc.summary.is_empty() {
            doc.summary.push('\n');
        }
        doc.summary.push_str(&note);
    }
    gated.kept = gated.kept.saturating_add(1);
    true
}

/// Remove the types only removed callables reached. Reach starts from the
/// values, from the types neither a value nor another type mentions, which a
/// package exports on their own, and, after projection, from a class or interface that kept a
/// callable needing a capability, which a reader can still use whatever
/// returned it. A type `original` never reached stays.
fn drop_unreached_types(original: &PackageDeclaration, projected: &mut PackageDeclaration) {
    let original_types = crate::packages::all_exported_types(original);
    let mentioned: BTreeSet<String> = original_types
        .iter()
        .copied()
        .flat_map(crate::packages::type_symbol_references)
        .collect();
    let reached_by_values = reached_types(original, Vec::new());
    let exported_alone: Vec<String> = original_types
        .iter()
        .map(|symbol| symbol.mangled_name.as_str().to_string())
        .filter(|mangled| !mentioned.contains(mangled) && !reached_by_values.contains(mangled))
        .collect();
    let reached_before = reached_types(original, exported_alone.clone());
    // Include `runtime_types` when walking `original` so inheritance through a
    // non-exported local intermediate class reaches an exported ancestor, while
    // keeping `projected_by_mangled` exported-only so unprojected `runtime_types`
    // entries cannot keep a class alive.
    let original_by_mangled = crate::packages::type_symbols_by_mangled(original, true);
    let projected_by_mangled = crate::packages::type_symbols_by_mangled(projected, false);
    let mut roots = exported_alone;
    for symbol in crate::packages::all_exported_types(projected) {
        collect_gated_member_roots(
            symbol,
            &original_by_mangled,
            &projected_by_mangled,
            &mut roots,
        );
    }
    let reached_after = reached_types(projected, roots);
    let stays = |symbol: &TypeSymbol| {
        let mangled = symbol.mangled_name.as_str();
        !reached_before.contains(mangled) || reached_after.contains(mangled)
    };
    projected.types.retain(|_, symbol| stays(symbol));
    let mut pending: Vec<&mut NamespaceSymbol> = projected.namespaces.values_mut().collect();
    while let Some(namespace) = pending.pop() {
        namespace.types.retain(|_, symbol| stays(symbol));
        pending.extend(namespace.namespaces.values_mut());
    }
}

fn collect_gated_member_roots(
    symbol: &TypeSymbol,
    original_by_mangled: &BTreeMap<&str, &TypeSymbol>,
    projected_by_mangled: &BTreeMap<&str, &TypeSymbol>,
    roots: &mut Vec<String>,
) {
    let gated = |methods: &BTreeMap<String, MethodSig>| {
        methods.values().any(|method| has_capabilities(&method.doc))
    };
    match &symbol.kind {
        TypeKind::Interface { methods, .. } => {
            if gated(methods) {
                roots.push(symbol.mangled_name.as_str().to_string());
            }
        }
        TypeKind::Class { methods, .. } => {
            let mut keep_symbol = gated(methods);
            if !symbol.type_only {
                let owners =
                    collect_gated_static_owners(symbol, original_by_mangled, projected_by_mangled);
                if !owners.is_empty() {
                    keep_symbol = true;
                    roots.extend(owners.into_iter().map(str::to_string));
                }
            }
            if keep_symbol {
                roots.push(symbol.mangled_name.as_str().to_string());
            }
        }
        TypeKind::NumberEnum { .. } | TypeKind::StringEnum { .. } | TypeKind::Alias { .. } => {}
    }
}

fn collect_gated_static_owners<'a>(
    symbol: &'a TypeSymbol,
    original_by_mangled: &BTreeMap<&'a str, &'a TypeSymbol>,
    projected_by_mangled: &BTreeMap<&'a str, &'a TypeSymbol>,
) -> BTreeSet<&'a str> {
    // Walk shadowing against `original` so removing a denied override on a
    // subclass cannot unshadow a base class's static member, then record every
    // exported owner whose unshadowed gated static survived in `projected`.
    // Recording the owner itself ensures a `type_only` ancestor reached through
    // a non-exported `runtime_types` intermediate class stays in `reached_after`.
    let orig_start = original_by_mangled
        .get(symbol.mangled_name.as_str())
        .copied()
        .unwrap_or(symbol);
    let mut owners = BTreeSet::new();
    crate::packages::walk_unshadowed_statics(
        orig_start,
        original_by_mangled,
        |orig_owner, member| {
            let owner_mangled = orig_owner.mangled_name.as_str();
            if owners.contains(owner_mangled) {
                return;
            }
            let Some(proj_owner) = projected_by_mangled.get(owner_mangled) else {
                return;
            };
            let TypeKind::Class {
                statics,
                static_accessors,
                ..
            } = &proj_owner.kind
            else {
                return;
            };
            let survived_gated = match member {
                crate::packages::StaticMember::Method(name, _) => statics
                    .get(name)
                    .is_some_and(|method| has_capabilities(&method.doc)),
                crate::packages::StaticMember::Accessor(orig_sa) => {
                    let target_setter = is_setter(&orig_sa.accessor);
                    static_accessors.iter().any(|sa| {
                        !sa.accessor.private_name()
                            && sa.visibility != crate::Visibility::Private
                            && sa.accessor.name() == orig_sa.accessor.name()
                            && is_setter(&sa.accessor) == target_setter
                            && has_capabilities(&sa.doc)
                    })
                }
            };
            if survived_gated {
                owners.insert(owner_mangled);
            }
        },
    );
    owners
}

fn has_capabilities(doc: &Option<DocComment>) -> bool {
    doc.as_ref().is_some_and(|doc| !doc.capabilities.is_empty())
}

fn is_setter(accessor: &crate::AccessorSig) -> bool {
    matches!(accessor, crate::AccessorSig::Setter { .. })
}

/// The mangled names of the types reached from `declaration`'s values, in
/// every namespace, and from `roots`, through the types they mention.
fn reached_types(declaration: &PackageDeclaration, roots: Vec<String>) -> BTreeSet<String> {
    let by_mangled = crate::packages::type_symbols_by_mangled(declaration, false);
    let mut values = vec![serde_json::to_value(&declaration.values)];
    let mut namespaces: Vec<&NamespaceSymbol> = declaration.namespaces.values().collect();
    while let Some(namespace) = namespaces.pop() {
        values.push(serde_json::to_value(&namespace.values));
        namespaces.extend(namespace.namespaces.values());
    }
    let mut pending = roots;
    pending.extend(crate::packages::type_references(&values));
    let mut reached = BTreeSet::new();
    while let Some(mangled) = pending.pop() {
        if !reached.insert(mangled.clone()) {
            continue;
        }
        let Some(symbol) = by_mangled.get(mangled.as_str()) else {
            continue;
        };
        pending.extend(crate::packages::type_symbol_references(symbol));
    }
    reached
}

/// Names and complete descriptions of the functions a program can call in an
/// already scoped declaration.
pub fn function_index(declaration: &PackageDeclaration) -> String {
    let mut lines = BTreeMap::new();
    for (name, value) in &declaration.values {
        index_function(&mut lines, name.clone(), value);
    }
    let mut pending: Vec<_> = declaration
        .namespaces
        .iter()
        .map(|(name, ns)| (name.clone(), ns))
        .collect();
    while let Some((prefix, namespace)) = pending.pop() {
        for (name, value) in &namespace.values {
            index_function(&mut lines, format!("{prefix}.{name}"), value);
        }
        pending.extend(
            namespace
                .namespaces
                .iter()
                .map(|(name, ns)| (format!("{prefix}.{name}"), ns)),
        );
    }
    lines.into_values().collect::<Vec<_>>().join("\n")
}

fn index_function(lines: &mut BTreeMap<String, String>, name: String, value: &ValueSymbol) {
    if value.type_only {
        return;
    }
    if let ValueKind::Function { doc, .. } = &value.kind {
        let description = doc
            .as_ref()
            .map(|doc| doc.summary.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        lines.insert(name.clone(), format!("{name}: {description}"));
    }
}

/// Select visible symbols and the transitive closure of their referenced types.
/// Callers must apply capability projection before selecting symbols.
pub fn select_documentation(
    declaration: &PackageDeclaration,
    names: &[String],
) -> Result<PackageDeclaration, String> {
    let mut visible: BTreeSet<String> = declaration.types.keys().cloned().collect();
    visible.extend(
        declaration
            .values
            .iter()
            .filter(|(_, value)| matches!(value.kind, ValueKind::Function { .. }))
            .map(|(name, _)| name.clone()),
    );
    let mut pending: Vec<_> = declaration
        .namespaces
        .iter()
        .map(|(name, ns)| (name.clone(), ns))
        .collect();
    while let Some((prefix, namespace)) = pending.pop() {
        visible.extend(
            namespace
                .values
                .iter()
                .filter(|(_, value)| matches!(value.kind, ValueKind::Function { .. }))
                .map(|(name, _)| format!("{prefix}.{name}")),
        );
        visible.extend(
            namespace
                .types
                .keys()
                .map(|name| format!("{prefix}.{name}")),
        );
        pending.extend(
            namespace
                .namespaces
                .iter()
                .map(|(name, ns)| (format!("{prefix}.{name}"), ns)),
        );
    }
    if names.is_empty() {
        return Err("Request at least one function or type".into());
    }
    for name in names {
        if !visible.contains(name) {
            let mut closest: Vec<_> = visible.iter().collect();
            closest.sort_by_key(|candidate| edit_distance(name, candidate));
            return Err(format!(
                "Unknown function or type `{name}`. Closest names: {}",
                closest
                    .into_iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    let requested: BTreeSet<_> = names.iter().map(String::as_str).collect();
    let mut selected = declaration.clone();
    selected
        .values
        .retain(|name, _| requested.contains(name.as_str()));
    let mut pending: Vec<_> = selected
        .namespaces
        .iter_mut()
        .map(|(name, ns)| (name.clone(), ns))
        .collect();
    while let Some((prefix, namespace)) = pending.pop() {
        namespace
            .values
            .retain(|name, _| requested.contains(format!("{prefix}.{name}").as_str()));
        pending.extend(
            namespace
                .namespaces
                .iter_mut()
                .map(|(name, ns)| (format!("{prefix}.{name}"), ns)),
        );
    }
    let roots = declaration
        .types
        .iter()
        .filter(|(name, _)| requested.contains(name.as_str()))
        .map(|(_, symbol)| symbol.mangled_name.as_str().to_owned())
        .collect();
    let reached = reached_types(&selected, roots);
    selected
        .types
        .retain(|_, symbol| reached.contains(symbol.mangled_name.as_str()));
    let mut pending: Vec<_> = selected.namespaces.values_mut().collect();
    while let Some(namespace) = pending.pop() {
        namespace
            .types
            .retain(|_, symbol| reached.contains(symbol.mangled_name.as_str()));
        pending.extend(namespace.namespaces.values_mut());
    }
    Ok(selected)
}

fn edit_distance(left: &str, right: &str) -> usize {
    let right: Vec<_> = right.chars().collect();
    let mut row: Vec<_> = (0..=right.len()).collect();
    for (i, a) in left.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, b) in right.iter().enumerate() {
            let previous = row[j + 1];
            row[j + 1] = (row[j] + 1)
                .min(previous + 1)
                .min(diagonal + usize::from(a != *b));
            diagonal = previous;
        }
    }
    row.last().copied().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Capabilities in `denied` are unavailable, ones in `noted` carry a note.
    struct Fixed {
        denied: &'static [&'static str],
        noted: &'static [&'static str],
    }

    impl Fixed {
        fn answer(&self, name: &str) -> Availability {
            if self.denied.contains(&name) {
                Availability::Denied
            } else if self.noted.contains(&name) {
                Availability::Available {
                    notes: vec![format!("`{name}` is restricted.")],
                }
            } else {
                Availability::OPEN
            }
        }
    }

    impl DocAvailability for Fixed {
        fn tag(&self, tag: &DocCapability) -> Availability {
            self.answer(&tag.capability)
        }

        fn capability(&self, name: &str) -> Availability {
            self.answer(name)
        }
    }

    fn declaration(source: &str) -> PackageDeclaration {
        crate::compile_package(
            "@acme/pkg",
            crate::ModulePath::from("lib"),
            &[crate::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source,
            }],
            &[],
        )
        .unwrap_or_else(|diagnostics| panic!("compile failed: {diagnostics:#?}"))
        .declaration
    }

    const SOURCE: &str = r#"
        export interface Issue { id: string; title: string; }
        export interface Draft { title: string; }
        export interface Team { name: string; }
        export interface Standalone { note: string; }

        /** List issues.
         * @capability acme.test/read */
        export function listIssues(team: Team): Issue[] { return []; }

        /** Create an issue.
         * @capability acme.test/write */
        export function createIssue(draft: Draft): Issue { return { id: "1", title: draft.title }; }

        /** Download an issue.
         * @capability acme.test/read
         * @capability acme.test/write */
        export function exportIssue(id: string): void {}

        export function helper(): string { return "x"; }

        export class Client {
            /** @capability acme.test/read */
            get(id: string): Issue { return { id, title: "" }; }
            /** @capability acme.test/write */
            update(draft: Draft): void {}
        }
    "#;

    #[test]
    fn selected_namespace_function_is_rendered() {
        let mut defs = declaration("export function inspect(): string { return 'ok'; }");
        let symbol = defs.values.remove("inspect").unwrap();
        defs.namespaces.insert(
            "nested".into(),
            NamespaceSymbol {
                name: "nested".into(),
                mangled_prefix: symbol.mangled_name.clone(),
                declaration_span: symbol.declaration_span,
                values: BTreeMap::from([("inspect".into(), symbol)]),
                types: BTreeMap::new(),
                namespaces: BTreeMap::new(),
                doc: None,
            },
        );
        assert!(function_index(&defs).contains("nested.inspect:"));
        let selected = select_documentation(&defs, &["nested.inspect".into()]).unwrap();
        let text = crate::packages::render_selected_declarations(&selected);
        assert!(text.contains("namespace nested"), "{text}");
        assert!(text.contains("function inspect("), "{text}");
    }

    #[test]
    fn selected_docs_preserve_type_predicates_and_their_references() {
        let defs = declaration(
            r#"
            export interface Choice { label: string; }
            export interface ChoiceAnswer { choice: Choice; }
            export function isChoiceAnswer(answer: unknown): answer is ChoiceAnswer {
                return typeof answer === "object" && answer !== null && "choice" in answer;
            }
        "#,
        );
        let selected = select_documentation(&defs, &["isChoiceAnswer".into()]).unwrap();
        let text = crate::packages::render_selected_declarations(&selected);
        assert!(
            text.contains("function isChoiceAnswer(answer: unknown): answer is ChoiceAnswer;"),
            "{text}"
        );
        assert!(text.contains("interface ChoiceAnswer {"), "{text}");
        assert!(text.contains("interface Choice {"), "{text}");
    }

    #[test]
    fn selected_docs_preserve_enum_members_in_type_predicates() {
        let defs = declaration(
            r#"
            export enum AnswerKind { Choice = "choice", Score = "score" }
            export function isChoice(kind: AnswerKind): kind is AnswerKind.Choice {
                return kind === AnswerKind.Choice;
            }
        "#,
        );
        let selected = select_documentation(&defs, &["isChoice".into()]).unwrap();
        let text = crate::packages::render_selected_declarations(&selected);
        assert!(
            text.contains("function isChoice(kind: AnswerKind): kind is AnswerKind.Choice;"),
            "{text}"
        );
    }

    #[test]
    fn selected_docs_preserve_generic_function_types_in_predicates() {
        let defs = declaration(
            r#"
            export function isIdentity(value: unknown): value is <T>(item: T) => T {
                return false;
            }
        "#,
        );
        let selected = select_documentation(&defs, &["isIdentity".into()]).unwrap();
        let text = crate::packages::render_selected_declarations(&selected);
        assert!(
            text.contains("function isIdentity(value: unknown): value is <T>(arg0: T) => T;"),
            "{text}"
        );
    }

    #[test]
    fn selected_docs_group_union_targets_for_generic_predicates() {
        let defs = declaration(
            r#"
            export function isPrimitive<T>(value: T): value is string | number {
                return typeof value === "string" || typeof value === "number";
            }
        "#,
        );
        let selected = select_documentation(&defs, &["isPrimitive".into()]).unwrap();
        let text = crate::packages::render_selected_declarations(&selected);
        assert!(
            text.contains("function isPrimitive<T>(value: T): value is T & (number | string);"),
            "{text}"
        );
    }

    #[test]
    fn selected_docs_follow_transitive_types_and_scope() {
        let defs = declaration(
            r#"
            export interface Leaf { value: string; }
            export interface Branch { leaf: Leaf; }
            /** First line.
             * Second line.
             * @param branch input */
            export function inspect(branch: Branch): void {}
            export function other(): void {}
        "#,
        );
        let index = function_index(&defs);
        assert!(
            index.contains("inspect: First line. Second line."),
            "{index}"
        );
        assert!(!index.contains("@param"));
        for names in [vec!["inspect".into()], vec!["Branch".into()]] {
            let selected = select_documentation(&defs, &names).unwrap();
            assert!(selected.types.contains_key("Branch"));
            assert!(selected.types.contains_key("Leaf"));
            assert!(!selected.values.contains_key("other"));
        }
        let scoped = project_declaration(
            &declaration(SOURCE),
            &Fixed {
                denied: &["acme.test/write"],
                noted: &[],
            },
        );
        assert!(!function_index(&scoped.declaration).contains("createIssue"));
        let error = select_documentation(&scoped.declaration, &["createIssue".into()]).unwrap_err();
        assert!(
            !error
                .split("Closest names:")
                .nth(1)
                .unwrap()
                .contains("createIssue")
        );
    }

    #[test]
    fn denied_callables_and_the_types_only_they_reach_are_removed() {
        let defs = declaration(SOURCE);
        let projection = project_declaration(
            &defs,
            &Fixed {
                denied: &["acme.test/write"],
                noted: &[],
            },
        );
        let declaration = &projection.declaration;
        assert!(projection.usable);
        assert!(declaration.values.contains_key("listIssues"));
        assert!(declaration.values.contains_key("helper"));
        assert!(!declaration.values.contains_key("createIssue"));
        // Every tag counts: one denied capability removes the callable.
        assert!(!declaration.values.contains_key("exportIssue"));
        assert!(declaration.types.contains_key("Issue"));
        assert!(declaration.types.contains_key("Team"));
        assert!(declaration.types.contains_key("Standalone"));
        assert!(!declaration.types.contains_key("Draft"));
        let Some(TypeKind::Class {
            methods,
            method_visibility,
            ..
        }) = declaration.types.get("Client").map(|symbol| &symbol.kind)
        else {
            panic!("Client stays");
        };
        assert!(methods.contains_key("get"));
        assert!(!methods.contains_key("update"));
        assert!(!method_visibility.contains_key("update"));
        // The compiled declaration is untouched.
        assert!(defs.values.contains_key("createIssue"));
    }

    #[test]
    fn a_class_keeps_its_place_by_what_it_still_offers() {
        let defs = declaration(
            r#"
            export interface Secret { value: string; }
            export interface Page { text: string; }
            export class Session {
                /** @capability acme.test/read */
                read(): Page { return { text: "" }; }
                /** @capability acme.test/write */
                rotate(): Secret { return { value: "" }; }
            }
            /** @capability acme.test/connect */
            export function connect(): Session { return new Session(); }
            "#,
        );
        let projection = project_declaration(
            &defs,
            &Fixed {
                denied: &["acme.test/connect", "acme.test/write"],
                noted: &[],
            },
        );
        let types = &projection.declaration.types;
        // Only the removed `connect` reached `Session`, but `read` still works.
        assert!(types.contains_key("Session"), "{types:?}");
        assert!(types.contains_key("Page"));
        // Only the removed `rotate` reached `Secret`.
        assert!(!types.contains_key("Secret"));
    }

    #[test]
    fn unscoped_projection_keeps_everything() {
        let defs = declaration(SOURCE);
        let projection = project_declaration(&defs, &Unscoped);
        assert_eq!(projection.declaration, defs);
        assert!(projection.usable);
    }

    #[test]
    fn types_reexported_from_sibling_modules_are_reached_by_the_signatures_naming_them() {
        let modules = [
            crate::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source: r#"
                    import type { SearchResult, Draft } from "./model";
                    export { SearchResult, Draft } from "./model";
                    /** @capability acme.test/read */
                    export function search(q: string): SearchResult[] { return []; }
                    /** @capability acme.test/write */
                    export function save(draft: Draft): void {}
                "#,
            },
            crate::PackageSourceModule {
                path: crate::ModulePath::from("model"),
                source: r#"
                    export interface SearchResult { title: string; }
                    export interface Draft { title: string; }
                "#,
            },
        ];
        let defs =
            crate::compile_package("@acme/pkg", crate::ModulePath::from("lib"), &modules, &[])
                .unwrap_or_else(|diagnostics| panic!("compile failed: {diagnostics:#?}"))
                .declaration;
        let Some(ValueKind::Function { ret, .. }) = defs.values.get("search").map(|v| &v.kind)
        else {
            panic!("search is a function");
        };
        let crate::Type::Array(element) = ret else {
            panic!("search returns an array: {ret:?}");
        };
        let crate::Type::InterfaceRef { mangled, .. } = element.as_ref() else {
            panic!("search returns interfaces: {element:?}");
        };
        assert_eq!(&defs.types["SearchResult"].mangled_name, mangled);

        let projection = project_declaration(
            &defs,
            &Fixed {
                denied: &["acme.test/write"],
                noted: &[],
            },
        );
        assert!(projection.declaration.types.contains_key("SearchResult"));
        assert!(!projection.declaration.types.contains_key("Draft"));

        let rendered = crate::packages::render_packages_d_ts(&[&defs], &[]);
        assert!(rendered.contains("interface SearchResult {"), "{rendered}");
        assert!(
            rendered.contains("search(q: string): SearchResult[]"),
            "{rendered}"
        );
    }

    #[test]
    fn notes_follow_the_summary() {
        let defs = declaration(SOURCE);
        let projection = project_declaration(
            &defs,
            &Fixed {
                denied: &[],
                noted: &["acme.test/read"],
            },
        );
        let rendered = crate::packages::render_declarations(&projection.declaration);
        assert!(
            rendered.contains(" * List issues.\n * `acme.test/read` is restricted.\n"),
            "{rendered}"
        );
        // One note per distinct sentence, however many tags repeat it.
        assert_eq!(rendered.matches("is restricted.").count(), 3, "{rendered}");
    }

    #[test]
    fn a_package_with_nothing_left_to_call_is_not_usable() {
        let defs = declaration(SOURCE);
        let projection = project_declaration(
            &defs,
            &Fixed {
                denied: &["acme.test/read", "acme.test/write"],
                noted: &[],
            },
        );
        // `helper` is left, but it needs no capability.
        assert!(!projection.usable);
        let gated_only = declaration(
            r#"
                export interface Issue { id: string; }
                /** @capability acme.test/read */
                export function listIssues(): Issue[] { return []; }
            "#,
        );
        let projection = project_declaration(
            &gated_only,
            &Fixed {
                denied: &["acme.test/read"],
                noted: &[],
            },
        );
        assert!(!projection.usable);
        assert!(projection.declaration.types.is_empty());
    }

    #[test]
    fn recursive_and_generic_types_terminate_and_stay_whole() {
        let defs = declaration(
            r#"
                export interface Node { children: Node[]; parent: Box<Node> | undefined; }
                export interface Box<T> { value: T; }
                /** @capability acme.test/read */
                export function tree(): Node { return { children: [], parent: undefined }; }
                /** @capability acme.test/write */
                export function boxed(): Box<string> { return { value: "" }; }
            "#,
        );
        let projection = project_declaration(
            &defs,
            &Fixed {
                denied: &["acme.test/write"],
                noted: &[],
            },
        );
        assert!(projection.declaration.types.contains_key("Node"));
        assert!(projection.declaration.types.contains_key("Box"));
    }

    #[test]
    fn known_context_normalizes_literals() {
        let defs = declaration(
            r#"
                /** @capability fs.read { path: "/a/../b.txt", recursive: true } */
                export function read(): void {}
                /** @capability fs.read { path: "notes.txt" } */
                export function readRelative(): void {}
            "#,
        );
        let Some(ValueKind::Function { doc: Some(doc), .. }) =
            defs.values.get("read").map(|symbol| &symbol.kind)
        else {
            panic!("read is documented");
        };
        let context = known_context(&doc.capabilities[0]);
        assert_eq!(
            context,
            serde_json::json!({ "path": "/b.txt", "recursive": true })
        );
        let Some(ValueKind::Function { doc: Some(doc), .. }) =
            defs.values.get("readRelative").map(|symbol| &symbol.kind)
        else {
            panic!("readRelative is documented");
        };
        // The runtime resolves a relative path against the working directory.
        assert_eq!(known_context(&doc.capabilities[0]), serde_json::json!({}));
    }

    #[test]
    fn regions_follow_availability() {
        let markdown = "Intro.\n\n<!-- submilli:if capability=\"acme.test/write\" -->\n\nWrite.\n\n<!-- submilli:endif -->\n\nEnd.\n";
        let denied = Fixed {
            denied: &["acme.test/write"],
            noted: &[],
        };
        assert_eq!(
            scoped_documentation(markdown, &denied).unwrap(),
            "Intro.\n\nEnd.\n"
        );
        assert_eq!(
            scoped_documentation(markdown, &Unscoped).unwrap(),
            "Intro.\n\nWrite.\n\nEnd.\n"
        );
        assert!(scoped_documentation("<!-- submilli:endif -->\n", &Unscoped).is_err());
    }

    #[test]
    fn static_accessors_follow_capability_projection() {
        let mut defs = declaration(
            r#"
            export interface Visible { value: string; }
            export interface Hidden { secret: string; }
            export class Store {}
            /** @capability acme.test/connect */
            export function connect(): Store { return new Store(); }
            "#,
        );
        let visible_ty = crate::Type::InterfaceRef {
            mangled: defs.types["Visible"].mangled_name.clone(),
            package: crate::Package(defs.package_name.clone()),
            name: "Visible".into(),
            args: Vec::new(),
        };
        let hidden_ty = crate::Type::InterfaceRef {
            mangled: defs.types["Hidden"].mangled_name.clone(),
            package: crate::Package(defs.package_name.clone()),
            name: "Hidden".into(),
            args: Vec::new(),
        };
        let store_mangled = defs.types["Store"].mangled_name.clone();
        let TypeKind::Class {
            static_accessors, ..
        } = &mut defs.types.get_mut("Store").unwrap().kind
        else {
            panic!("Store is a class");
        };
        static_accessors.push(crate::StaticAccessorSig {
            accessor: crate::AccessorSig::Getter {
                name: "current".into(),
                ret_ty: visible_ty,
                private_name: false,
                abstract_member: false,
            },
            function: crate::mangle::extend(
                &crate::mangle::static_member(&store_mangled, "current"),
                "<get>",
            ),
            visibility: crate::Visibility::Public,
            inherited_from: None,
            reads_this: false,
            doc: crate::doc_comment::doc(crate::FileId(0), "/** @capability acme.test/read */"),
        });
        static_accessors.push(crate::StaticAccessorSig {
            accessor: crate::AccessorSig::Setter {
                name: "secret".into(),
                param: crate::Param::new("v", hidden_ty),
                private_name: false,
                abstract_member: false,
            },
            function: crate::mangle::extend(
                &crate::mangle::static_member(&store_mangled, "secret"),
                "<set>",
            ),
            visibility: crate::Visibility::Public,
            inherited_from: None,
            reads_this: false,
            doc: crate::doc_comment::doc(crate::FileId(0), "/** @capability acme.test/write */"),
        });

        let projection = project_declaration(
            &defs,
            &Fixed {
                denied: &["acme.test/connect", "acme.test/write"],
                noted: &[],
            },
        );
        let types = &projection.declaration.types;
        // `connect` was removed, but `Store` stays because `static get current` is kept.
        assert!(types.contains_key("Store"), "{types:?}");
        assert!(types.contains_key("Visible"), "{types:?}");
        assert!(!types.contains_key("Hidden"), "{types:?}");
        let TypeKind::Class {
            static_accessors, ..
        } = &types["Store"].kind
        else {
            panic!("Store is a class");
        };
        assert_eq!(static_accessors.len(), 1);
        assert_eq!(static_accessors[0].accessor.name(), "current");
    }

    #[test]
    fn private_static_accessor_capabilities_do_not_affect_projection() {
        let mut defs = declaration(
            r#"
            export class Store {}
            export function helper(): number { return 1; }
            /** @capability acme.test/connect */
            export function connect(): Store { return new Store(); }
            "#,
        );
        let store_mangled = defs.types["Store"].mangled_name.clone();
        let TypeKind::Class {
            static_accessors, ..
        } = &mut defs.types.get_mut("Store").unwrap().kind
        else {
            panic!("Store is a class");
        };
        static_accessors.push(crate::StaticAccessorSig {
            accessor: crate::AccessorSig::Getter {
                name: "_internal".into(),
                ret_ty: crate::Type::String,
                private_name: false,
                abstract_member: false,
            },
            function: crate::mangle::extend(
                &crate::mangle::static_member(&store_mangled, "_internal"),
                "<get>",
            ),
            visibility: crate::Visibility::Private,
            inherited_from: None,
            reads_this: false,
            doc: crate::doc_comment::doc(crate::FileId(0), "/** @capability acme.test/internal */"),
        });
        static_accessors.push(crate::StaticAccessorSig {
            accessor: crate::AccessorSig::Getter {
                name: "#brand".into(),
                ret_ty: crate::Type::String,
                private_name: true,
                abstract_member: false,
            },
            function: crate::mangle::extend(
                &crate::mangle::static_member(&store_mangled, "#brand"),
                "<get>",
            ),
            visibility: crate::Visibility::Private,
            inherited_from: None,
            reads_this: false,
            doc: crate::doc_comment::doc(crate::FileId(0), "/** @capability acme.test/brand */"),
        });

        // Denying private capabilities must not mark the package unusable.
        let denied_private = project_declaration(
            &defs,
            &Fixed {
                denied: &["acme.test/internal", "acme.test/brand"],
                noted: &[],
            },
        );
        assert!(denied_private.usable);

        // Denying `connect` removes `Store` even though private static accessors' capabilities are allowed.
        let denied_public = project_declaration(
            &defs,
            &Fixed {
                denied: &["acme.test/connect"],
                noted: &[],
            },
        );
        assert!(!denied_public.usable);
        assert!(!denied_public.declaration.types.contains_key("Store"));
    }

    #[test]
    fn a_type_only_function_does_not_drive_projection_usability() {
        let mut defs = declaration(SOURCE);
        defs.types.remove("Client");
        defs.values.get_mut("listIssues").unwrap().type_only = true;

        assert!(!function_index(&defs).contains("listIssues"));
        assert!(function_index(&defs).contains("createIssue"));
        assert!(select_documentation(&defs, &["listIssues".into()]).is_ok());

        let deny_write = Fixed {
            denied: &["acme.test/write"],
            noted: &[],
        };
        let projection = project_declaration(&defs, &deny_write);
        assert!(!projection.usable, "nothing gated is left to call");
        assert!(projection.declaration.values.contains_key("listIssues"));

        let deny_read = Fixed {
            denied: &["acme.test/read"],
            noted: &[],
        };
        let projection = project_declaration(&defs, &deny_read);
        assert!(projection.usable);
        assert!(!projection.declaration.values.contains_key("listIssues"));
        assert!(!projection.declaration.types.contains_key("Team"));
    }

    #[test]
    fn type_only_class_statics_do_not_drive_projection_usability() {
        let mut denied_fn = declaration(
            r#"
                export class Client {
                    /** @capability acme.test/read */
                    static open(): Client { return new Client(); }
                }
                /** @capability acme.test/write */
                export function write(): Client { return new Client(); }
            "#,
        );
        let client_mangled = denied_fn.types["Client"].mangled_name.clone();
        if let TypeKind::Class {
            static_accessors, ..
        } = &mut denied_fn.types.get_mut("Client").unwrap().kind
        {
            static_accessors.push(crate::StaticAccessorSig {
                accessor: crate::AccessorSig::Getter {
                    name: "current".into(),
                    ret_ty: crate::Type::String,
                    private_name: false,
                    abstract_member: false,
                },
                function: crate::mangle::extend(
                    &crate::mangle::static_member(&client_mangled, "current"),
                    "<get>",
                ),
                visibility: crate::Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: crate::doc_comment::doc(crate::FileId(0), "/** @capability acme.test/read */"),
            });
        }
        denied_fn.types.get_mut("Client").unwrap().type_only = true;
        let projection = project_declaration(
            &denied_fn,
            &Fixed {
                denied: &["acme.test/write"],
                noted: &[],
            },
        );
        assert!(
            !projection.usable,
            "unreachable static methods/accessors on a type-only class must not mark the package usable"
        );
        assert!(
            !projection.declaration.types.contains_key("Client"),
            "unreachable static methods/accessors on a type-only class must not keep the class alive"
        );

        let mut ungated_factory = declaration(
            r#"
                export interface AdminOptions { force: boolean; }
                export interface AccessorSecret { token: string; }
                export interface SetterSecret { key: string; }
                export class Handle {
                    /** @capability acme.test/admin */
                    static reset(opts: AdminOptions): void {}
                    /** @capability acme.test/audit */
                    static audit(): void {}
                }
                export function make(): Handle { return new Handle(); }
            "#,
        );
        let secret_ty = crate::Type::InterfaceRef {
            mangled: ungated_factory.types["AccessorSecret"].mangled_name.clone(),
            package: crate::Package(ungated_factory.package_name.clone()),
            name: "AccessorSecret".into(),
            args: Vec::new(),
        };
        let setter_secret_ty = crate::Type::InterfaceRef {
            mangled: ungated_factory.types["SetterSecret"].mangled_name.clone(),
            package: crate::Package(ungated_factory.package_name.clone()),
            name: "SetterSecret".into(),
            args: Vec::new(),
        };
        let handle_mangled = ungated_factory.types["Handle"].mangled_name.clone();
        if let TypeKind::Class {
            static_accessors, ..
        } = &mut ungated_factory.types.get_mut("Handle").unwrap().kind
        {
            static_accessors.push(crate::StaticAccessorSig {
                accessor: crate::AccessorSig::Getter {
                    name: "secret".into(),
                    ret_ty: secret_ty,
                    private_name: false,
                    abstract_member: false,
                },
                function: crate::mangle::extend(
                    &crate::mangle::static_member(&handle_mangled, "secret"),
                    "<get>",
                ),
                visibility: crate::Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: crate::doc_comment::doc(
                    crate::FileId(0),
                    "/** @capability acme.test/admin */",
                ),
            });
            static_accessors.push(crate::StaticAccessorSig {
                accessor: crate::AccessorSig::Setter {
                    name: "secretKey".into(),
                    param: crate::Param::new("v", setter_secret_ty),
                    private_name: false,
                    abstract_member: false,
                },
                function: crate::mangle::extend(
                    &crate::mangle::static_member(&handle_mangled, "secretKey"),
                    "<set>",
                ),
                visibility: crate::Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: crate::doc_comment::doc(
                    crate::FileId(0),
                    "/** @capability acme.test/admin */",
                ),
            });
            static_accessors.push(crate::StaticAccessorSig {
                accessor: crate::AccessorSig::Getter {
                    name: "auditLog".into(),
                    ret_ty: crate::Type::String,
                    private_name: false,
                    abstract_member: false,
                },
                function: crate::mangle::extend(
                    &crate::mangle::static_member(&handle_mangled, "auditLog"),
                    "<get>",
                ),
                visibility: crate::Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: crate::doc_comment::doc(
                    crate::FileId(0),
                    "/** @capability acme.test/audit */",
                ),
            });
            static_accessors.push(crate::StaticAccessorSig {
                accessor: crate::AccessorSig::Getter {
                    name: "#brand".into(),
                    ret_ty: crate::Type::String,
                    private_name: true,
                    abstract_member: false,
                },
                function: crate::mangle::extend(
                    &crate::mangle::static_member(&handle_mangled, "#brand"),
                    "<get>",
                ),
                visibility: crate::Visibility::Private,
                inherited_from: None,
                reads_this: false,
                doc: crate::doc_comment::doc(
                    crate::FileId(0),
                    "/** @capability acme.test/admin */",
                ),
            });
        }
        ungated_factory.types.get_mut("Handle").unwrap().type_only = true;
        let projection = project_declaration(
            &ungated_factory,
            &Fixed {
                denied: &["acme.test/admin"],
                noted: &["acme.test/audit"],
            },
        );
        assert!(
            projection.usable,
            "a denied static on a type-only class must not hide an ungated factory"
        );
        assert!(projection.declaration.types.contains_key("Handle"));
        assert!(
            !projection.declaration.types.contains_key("AdminOptions"),
            "types only reached by a denied static on a type-only class must be dropped"
        );
        assert!(
            !projection.declaration.types.contains_key("AccessorSecret"),
            "types only reached by a denied static getter on a type-only class must be dropped"
        );
        assert!(
            !projection.declaration.types.contains_key("SetterSecret"),
            "types only reached by a denied static setter on a type-only class must be dropped"
        );
        let TypeKind::Class {
            statics,
            static_accessors,
            ..
        } = &projection.declaration.types["Handle"].kind
        else {
            panic!("Handle is a class");
        };
        assert!(
            !statics.contains_key("reset"),
            "denied static on a type-only class must still be removed"
        );
        assert_eq!(
            statics["audit"].doc.as_ref().map(|d| d.summary.as_str()),
            Some("`acme.test/audit` is restricted."),
            "available static on a type-only class still receives policy notes"
        );
        assert_eq!(static_accessors.len(), 2);
        assert_eq!(static_accessors[0].accessor.name(), "auditLog");
        assert_eq!(
            static_accessors[0].doc.as_ref().map(|d| d.summary.as_str()),
            Some("`acme.test/audit` is restricted."),
            "available static accessor on a type-only class still receives policy notes"
        );
        assert_eq!(static_accessors[1].accessor.name(), "#brand");

        // A value-exported subclass of a type-only base makes inherited unshadowed
        // statics and static accessors callable, keeping `Sub`, `Base`, and return types alive.
        let mut sub_pkg = declaration(
            r#"
                export interface Visible { value: string; }
                export class Base {}
                export class Sub extends Base {}
                /** @capability acme.test/connect */
                export function connect(): Sub { return new Sub(); }
            "#,
        );
        let visible_ty = crate::Type::InterfaceRef {
            mangled: sub_pkg.types["Visible"].mangled_name.clone(),
            package: crate::Package(sub_pkg.package_name.clone()),
            name: "Visible".into(),
            args: Vec::new(),
        };
        let base_mangled = sub_pkg.types["Base"].mangled_name.clone();
        if let TypeKind::Class {
            static_accessors, ..
        } = &mut sub_pkg.types.get_mut("Base").unwrap().kind
        {
            static_accessors.push(crate::StaticAccessorSig {
                accessor: crate::AccessorSig::Getter {
                    name: "current".into(),
                    ret_ty: visible_ty,
                    private_name: false,
                    abstract_member: false,
                },
                function: crate::mangle::extend(
                    &crate::mangle::static_member(&base_mangled, "current"),
                    "<get>",
                ),
                visibility: crate::Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: crate::doc_comment::doc(crate::FileId(0), "/** @capability acme.test/read */"),
            });
        }
        sub_pkg.types.get_mut("Base").unwrap().type_only = true;
        let sub_proj = project_declaration(
            &sub_pkg,
            &Fixed {
                denied: &["acme.test/connect"],
                noted: &[],
            },
        );
        assert!(
            sub_proj.usable,
            "inherited static accessor on value-exported Sub keeps package usable"
        );
        assert!(sub_proj.declaration.types.contains_key("Sub"));
        assert!(sub_proj.declaration.types.contains_key("Base"));
        assert!(sub_proj.declaration.types.contains_key("Visible"));

        // Removing a denied overriding static on `Sub` must not unshadow an
        // allowed static on `Base`, and declaring only a denied getter on `Sub`
        // shadows `Base`'s allowed setter of the same name.
        let mut override_pkg = declaration(
            r#"
                export class Base {
                    /** @capability acme.test/read */
                    static action(): void {}
                }
                export class Sub extends Base {
                    /** @capability acme.test/admin */
                    static action(): void {}
                }
                /** @capability acme.test/connect */
                export function connect(): Sub { return new Sub(); }
            "#,
        );
        let override_base_mangled = override_pkg.types["Base"].mangled_name.clone();
        if let TypeKind::Class {
            static_accessors, ..
        } = &mut override_pkg.types.get_mut("Base").unwrap().kind
        {
            static_accessors.push(crate::StaticAccessorSig {
                accessor: crate::AccessorSig::Setter {
                    name: "target".into(),
                    param: crate::Param::new("v", crate::Type::String),
                    private_name: false,
                    abstract_member: false,
                },
                function: crate::mangle::extend(
                    &crate::mangle::static_member(&override_base_mangled, "target"),
                    "<set>",
                ),
                visibility: crate::Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: crate::doc_comment::doc(crate::FileId(0), "/** @capability acme.test/read */"),
            });
        }
        let override_sub_mangled = override_pkg.types["Sub"].mangled_name.clone();
        if let TypeKind::Class {
            static_accessors, ..
        } = &mut override_pkg.types.get_mut("Sub").unwrap().kind
        {
            static_accessors.push(crate::StaticAccessorSig {
                accessor: crate::AccessorSig::Getter {
                    name: "target".into(),
                    ret_ty: crate::Type::String,
                    private_name: false,
                    abstract_member: false,
                },
                function: crate::mangle::extend(
                    &crate::mangle::static_member(&override_sub_mangled, "target"),
                    "<get>",
                ),
                visibility: crate::Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: crate::doc_comment::doc(
                    crate::FileId(0),
                    "/** @capability acme.test/admin */",
                ),
            });
        }
        override_pkg.types.get_mut("Base").unwrap().type_only = true;
        let override_proj = project_declaration(
            &override_pkg,
            &Fixed {
                denied: &["acme.test/admin", "acme.test/connect"],
                noted: &[],
            },
        );
        assert!(
            !override_proj.usable,
            "shadowed allowed base static must not make package usable when Sub's override is denied"
        );
        assert!(
            !override_proj.declaration.types.contains_key("Sub"),
            "removing Sub's denied override must not unshadow Base's static"
        );
        assert!(!override_proj.declaration.types.contains_key("Base"));

        // Private and `#private` static methods never affect `usable` and are preserved.
        let mut priv_static_pkg = declaration(
            r#"
                export class Store {
                    /** @capability acme.test/secret */
                    private static hidden(): void {}
                }
                export function helper(): number { return 1; }
            "#,
        );
        if let TypeKind::Class { statics, .. } =
            &mut priv_static_pkg.types.get_mut("Store").unwrap().kind
        {
            statics.insert(
                "#brand".into(),
                MethodSig {
                    overloads: Vec::new(),
                    optional: false,
                    generics: crate::GenericParameters::default(),
                    params: Vec::new(),
                    ret: crate::Type::Void,
                    predicate: None,
                    private_name: true,
                    abstract_member: false,
                    inherited_from: None,
                    reads_this: false,
                    doc: crate::doc_comment::doc(
                        crate::FileId(0),
                        "/** @capability acme.test/secret */",
                    ),
                },
            );
        }
        let priv_proj = project_declaration(
            &priv_static_pkg,
            &Fixed {
                denied: &["acme.test/secret"],
                noted: &[],
            },
        );
        assert!(
            priv_proj.usable,
            "denied private/#private static methods must not hide a usable package"
        );
        assert!(
            priv_proj.declaration.types["Store"]
                .kind
                .has_private_names(),
            "denied `#private` static method must be preserved so `#private;` stays in .d.ts"
        );

        // Inheriting a `type_only` base's allowed gated static through a non-exported
        // `runtime_types` intermediate class retains `Sub`, `Base`, and `Visible`.
        let mut mid_pkg = declaration(
            r#"
                export interface Visible { value: string; }
                export class Base {
                    /** @capability acme.test/read */
                    static current(): Visible { return { value: "ok" }; }
                }
                class Mid extends Base {}
                export class Sub extends Mid {}
                /** @capability acme.test/connect */
                export function connect(b: Base): Sub {
                    void b;
                    return new Sub();
                }
            "#,
        );
        mid_pkg.types.get_mut("Base").unwrap().type_only = true;
        let mid_proj = project_declaration(
            &mid_pkg,
            &Fixed {
                denied: &["acme.test/connect"],
                noted: &[],
            },
        );
        assert!(mid_proj.usable);
        assert!(mid_proj.declaration.types.contains_key("Sub"));
        assert!(mid_proj.declaration.types.contains_key("Base"));
        assert!(mid_proj.declaration.types.contains_key("Visible"));
    }
}
