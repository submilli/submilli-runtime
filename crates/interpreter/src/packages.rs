//! Package discovery over the standard library, plus the prelude built-in
//! catalog (`builtins` / `builtin_docs`).
//!
//! In MVP the resolvable set is the stdlib — there is no registry yet. Each
//! module's exported declarations render to `.d.subm`-style text directly from
//! its [`PackageDeclaration`] (the public symbol model). Shared by the MCP
//! `packages.*` / `builtins.docs` tools, the server's REST surface, and the
//! `submilli docs` / `search` / `builtins` CLI commands.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use crate::docs_view::{DocAvailability, Unscoped, project_declaration};
use crate::runtime::prelude::declaration::prelude_package_declaration;
use crate::stdlib::Stdlib;
use crate::types::escape_string_literal;
use crate::{
    ClassExtends, DocCapabilityBindingKind, DocCapabilityLiteral, DocComment, NamespaceSymbol,
    PackageDeclaration, Param, Type, TypeKind, TypePredicate, TypeSymbol, ValueKind,
};
#[cfg(test)]
use crate::{FileId, Span, ValueSymbol};

/// Internal plumbing imported by the fs/http shims; never user-facing.
const INTERNAL_MODULE: &str = "submilli:security";

/// A module's full documentation: its one-line description and `.d.subm`
/// declarations.
pub struct ModuleDoc {
    pub name: String,
    pub description: String,
    pub declarations: String,
}

/// Who reads the declarations. Capability bindings help authors grant access;
/// agents need only the usage notes already added by policy projection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DocAudience {
    Author,
    Agent,
}

/// A search result — name + one-line description.
pub struct ModuleSummary {
    pub name: String,
    pub description: String,
}

/// Documentation for a stdlib module, or `None` if `name` isn't one (callers
/// handle `@mcp/*` and unknown names). Every module resolves, opt-in ones such
/// as `submilli:git` included; what a caller's scope shows is its own decision.
pub fn docs(name: &str) -> Option<ModuleDoc> {
    Stdlib::core().docs(name)
}

/// Modules whose name, description, or an exported symbol contains `query`
/// (case-insensitive). An empty query lists every module.
pub fn search(query: &str) -> Vec<ModuleSummary> {
    Stdlib::core().search(query)
}

/// Discovery over the modules of a [`Stdlib`]: what the free functions above do
/// for [`Stdlib::core`], for any set.
impl Stdlib {
    /// The modules of this set as a reader sees them: each narrowed to what
    /// `availability` allows, and a module with nothing left to call
    /// left out.
    pub fn view(self, availability: &dyn DocAvailability) -> StdlibView {
        self.view_where(availability, |_, usable| usable)
    }

    /// [`Self::view`], with the host deciding which modules to keep: `keep`
    /// gets each module's name and whether it is usable, for a module the
    /// host shows on a condition of its own.
    pub fn view_where(
        self,
        availability: &dyn DocAvailability,
        keep: impl Fn(&str, bool) -> bool,
    ) -> StdlibView {
        let modules = user_modules(self)
            .iter()
            .filter_map(|defs| {
                let projection = project_declaration(defs, availability);
                keep(&defs.package_name, projection.usable).then_some(projection.declaration)
            })
            .collect();
        StdlibView { modules }
    }

    /// [`docs`] over the modules of this set.
    pub fn docs(self, name: &str) -> Option<ModuleDoc> {
        self.view(&Unscoped).docs(name)
    }

    /// [`search`] over the modules of this set.
    pub fn search(self, query: &str) -> Vec<ModuleSummary> {
        self.view(&Unscoped).search(query)
    }

    /// [`resolve`] over the modules of this set.
    pub fn resolve(self, name: &str) -> Resolution {
        self.view(&Unscoped).resolve(name)
    }

    /// [`suggest_filtered`] over the modules of this set.
    pub fn suggest_filtered(
        self,
        name: &str,
        extra: &[String],
        visible: impl Fn(&str) -> bool,
    ) -> Option<String> {
        self.view(&Unscoped).suggest_filtered(name, extra, visible)
    }

    /// [`catalog_filtered`] over the modules of this set.
    pub fn catalog_filtered(
        self,
        extra: Vec<CatalogEntry>,
        visible: impl Fn(&str) -> bool,
    ) -> Catalog {
        self.view(&Unscoped).catalog_filtered(extra, visible)
    }

    /// [`render_stdlib_d_ts`] for the modules of this set.
    pub fn render_stdlib_d_ts(self) -> String {
        let mut out = String::new();
        for defs in &editor_stdlib_modules(self) {
            render_declare_module(&mut out, defs);
        }
        out.trim_end().to_string()
    }

    /// [`render_packages_d_ts`] against the modules of this set.
    pub fn render_packages_d_ts(
        self,
        packages: &[&PackageDeclaration],
        context: &[&PackageDeclaration],
    ) -> String {
        let stdlib = editor_stdlib_modules(self);
        let exporters = TypeExporters::new(
            stdlib
                .iter()
                .chain(packages.iter().copied())
                .chain(context.iter().copied()),
        );
        let globals = global_classes();
        let mut out = String::new();
        for defs in packages {
            let defs = with_public_type_names(defs);
            let defs = defs.as_ref();
            let _ = writeln!(out, "declare module \"{}\" {{", defs.package_name);
            let imports = block_imports(defs, &exporters);
            for (local, (public, module)) in &imports.types {
                if local == public {
                    let _ = writeln!(out, "  import type {{ {local} }} from \"{module}\";");
                } else {
                    let _ = writeln!(
                        out,
                        "  import type {{ {public} as {local} }} from \"{module}\";"
                    );
                }
            }
            let prepared = PreparedTsModule::for_module(defs, &imports);
            let parent = |extends: &ClassExtends| {
                if let Some(local) = imports.parents.get(extends.parent.as_str()) {
                    let local = prepared.local_type_name(local, &extends.parent);
                    return Some(ts_named_type(local, &extends.args));
                }
                // A package value of the global's name would hide it; the class
                // then renders without its parent rather than extend the value.
                let global = globals.get(extends.parent.as_str())?;
                if declares(&prepared.defs, global, true) {
                    return None;
                }
                Some(ts_named_type(global, &extends.args))
            };
            render_ts_declarations(&mut out, &prepared, "  ", "export ", &parent);
            let _ = writeln!(out, "}}\n");
        }
        out.trim_end().to_string()
    }
}

/// The standard library modules one reader can use, from [`Stdlib::view`].
/// Docs, search, suggestions and the catalog all read this one set, so none
/// of them advertises what another leaves out.
pub struct StdlibView {
    modules: Vec<PackageDeclaration>,
}

impl StdlibView {
    /// The names of the modules in the view.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.modules.iter().map(|defs| defs.package_name.as_str())
    }

    /// Whether the view has the module `name`.
    pub fn contains(&self, name: &str) -> bool {
        self.declaration(name).is_some()
    }

    /// The narrowed declaration of the module `name`.
    pub fn declaration(&self, name: &str) -> Option<&PackageDeclaration> {
        self.modules.iter().find(|defs| defs.package_name == name)
    }

    /// [`docs`] over the view.
    pub fn docs(&self, name: &str) -> Option<ModuleDoc> {
        self.docs_for(name, DocAudience::Author)
    }

    /// Render a module's narrowed declaration for the requested reader.
    pub fn docs_for(&self, name: &str, audience: DocAudience) -> Option<ModuleDoc> {
        self.declaration(name).map(|defs| ModuleDoc {
            name: defs.package_name.clone(),
            description: module_description(&defs.package_name).to_string(),
            declarations: render_declarations_for(defs, audience),
        })
    }

    /// [`search`] over the view.
    pub fn search(&self, query: &str) -> Vec<ModuleSummary> {
        let q = query.trim().to_lowercase();
        self.modules
            .iter()
            .filter(|defs| matches_query(defs, &q))
            .map(|defs| ModuleSummary {
                name: defs.package_name.clone(),
                description: module_description(&defs.package_name).to_string(),
            })
            .collect()
    }

    /// [`resolve`] over the view.
    pub fn resolve(&self, name: &str) -> Resolution {
        if let Some(doc) = self.docs(name) {
            return Resolution::Module(doc);
        }
        match builtin_lookup(name) {
            BuiltinLookup::Found(declarations) => Resolution::Builtin {
                name: name.to_string(),
                declarations,
            },
            BuiltinLookup::UnknownMember {
                path,
                member,
                members,
            } => Resolution::UnknownMember {
                path,
                member,
                members,
            },
            BuiltinLookup::Unknown => Resolution::Unknown,
        }
    }

    /// [`suggest_filtered`] over the view.
    pub fn suggest_filtered(
        &self,
        name: &str,
        extra: &[String],
        visible: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let mut candidates: Vec<String> = self.search("").into_iter().map(|m| m.name).collect();
        let builtins = builtins();
        candidates.extend(builtins.types);
        candidates.extend(builtins.namespaces);
        candidates.extend(extra.iter().cloned());
        candidates.retain(|candidate| visible(candidate));

        // Only the head segment is in question: `Temporel.Instant` misses because
        // of `Temporel`, and the tail only inflates the distance past threshold.
        let query = name.split('.').find(|s| !s.is_empty()).unwrap_or(name);

        if let Some((_, replacement)) = OMITTED_GLOBALS
            .iter()
            .find(|(omitted, _)| omitted.eq_ignore_ascii_case(name))
        {
            return Some((*replacement).to_string());
        }

        // Never offer the query back to the caller: a name that resolved nowhere is
        // not its own repair, however it was spelled.
        let is_self = |c: &String| c.eq_ignore_ascii_case(name);
        // An exact scheme-stripped tail is not an edit-distance guess. `fs` is
        // `submilli:fs`; the length guard below must not drop it.
        if let Some(hit) = candidates
            .iter()
            .find(|c| !is_self(c) && name_tail(c).eq_ignore_ascii_case(query))
        {
            return Some(hit.clone());
        }
        // `closest_match` floors its threshold at 2 edits, so a one- or two-character
        // query sits within reach of an unrelated name. Below that length there is no
        // signal to match on.
        if query.len() < 3 {
            return None;
        }
        // Match full names and scheme-stripped tails in one pass, so the globally
        // closest key wins: `htp` should reach `submilli:http` (one edit from its
        // tail) rather than whichever unrelated full name lands inside threshold.
        let mut keys: Vec<(&str, &str)> = Vec::new();
        for c in candidates.iter().filter(|c| !is_self(c)) {
            keys.push((c.as_str(), c.as_str()));
            let tail = name_tail(c);
            if tail != c.as_str() {
                keys.push((tail, c.as_str()));
            }
        }
        let hit = crate::did_you_mean::closest_match(query, keys.iter().map(|(k, _)| *k))?;
        keys.iter()
            .find(|(k, _)| *k == hit)
            .map(|(_, owner)| (*owner).to_string())
    }

    /// [`catalog_filtered`] over the view.
    pub fn catalog_filtered(
        &self,
        extra: Vec<CatalogEntry>,
        visible: impl Fn(&str) -> bool,
    ) -> Catalog {
        let mut entries: Vec<CatalogEntry> = self
            .search("")
            .into_iter()
            .map(|m| CatalogEntry {
                name: m.name,
                source: SOURCE_STDLIB.to_string(),
                description: m.description,
            })
            .collect();
        entries.extend(extra);
        entries.retain(|entry| visible(&entry.name));
        let remaining = entries.len().saturating_sub(CATALOG_LIMIT);
        entries.truncate(CATALOG_LIMIT);
        Catalog { entries, remaining }
    }

    /// A bare name against this view's module tails, plus any `extra` full names
    /// the caller can also resolve (registry packages, `@mcp/<server>`).
    ///
    /// `fs` is not a package name; it is the tail of `submilli:fs`. An exact,
    /// unique tail is that module. A tail shared with another visible name is
    /// ambiguous — serving one would hide the other. A name that already has a
    /// scheme or scope is a miss here: it was written as a package name, and a
    /// typo of one is an edit-distance question, not a forgotten prefix.
    pub fn match_bare_name(&self, name: &str, extra: &[String]) -> BareNameMatch {
        self.match_bare_name_for(name, extra, DocAudience::Author)
    }

    /// [`Self::match_bare_name`], rendering a unique match for `audience`.
    pub fn match_bare_name_for(
        &self,
        name: &str,
        extra: &[String],
        audience: DocAudience,
    ) -> BareNameMatch {
        if !is_bare_name(name) {
            return BareNameMatch::Miss;
        }
        let has_tail = |candidate: &str| name_tail(candidate).eq_ignore_ascii_case(name);
        let modules: Vec<String> = self
            .names()
            .filter(|module| has_tail(module))
            .map(str::to_string)
            .collect();
        if modules.is_empty() {
            // A tail shared only by non-stdlib packages is an ordinary
            // suggestion question, not a forgotten scheme.
            return BareNameMatch::Miss;
        }
        let mut names = modules.clone();
        // The module already names a repeated module, so it must not turn a
        // unique hit into an ambiguity. Package names are case-sensitive, so
        // this comparison is case-insensitive but duplicate extras stay exact.
        names.extend(
            extra
                .iter()
                .filter(|candidate| {
                    has_tail(candidate)
                        && !modules
                            .iter()
                            .any(|module| module.eq_ignore_ascii_case(candidate))
                })
                .cloned(),
        );
        names.sort();
        names.dedup();
        match names.as_slice() {
            [module] => self
                .docs_for(module, audience)
                .map_or(BareNameMatch::Miss, BareNameMatch::Unique),
            _ => BareNameMatch::Ambiguous(names),
        }
    }

    /// Whether `name` is a bare name whose exact tail is a module in this view.
    /// Lets a caller skip building other catalogs when it is not.
    pub fn has_bare_tail(&self, name: &str) -> bool {
        is_bare_name(name)
            && self
                .names()
                .any(|module| name_tail(module).eq_ignore_ascii_case(name))
    }
}

/// A bare name matched against standard-library module tails.
pub enum BareNameMatch {
    /// Not a bare name, or not the tail of a visible module.
    Miss,
    /// Exactly one visible module has this tail, and no other catalog name does.
    Unique(ModuleDoc),
    /// Several full names share the tail. Listed in sorted order.
    Ambiguous(Vec<String>),
}

/// A package name with no scheme, scope, or member path: `fs`, not
/// `submilli:fs`, `@org/fs`, or `fs.read`.
fn is_bare_name(name: &str) -> bool {
    !name.is_empty() && !name.contains([':', '@', '/', '.', '\\', ' '])
}

/// The language built-ins always in scope without an `import`: headline prelude
/// types (`Array`, `Map`, `String`, …) and the namespace globals (`Math`,
/// `Temporal`, and the `JSON` compiler intrinsic). Backs the `{builtins}` prompt
/// placeholder and the `builtins.docs` tool.
pub struct Builtins {
    pub types: Vec<String>,
    pub namespaces: Vec<String>,
}

/// `JSON` is declared as a value. The catalog still lists it with the
/// namespaces agents already look in (`Math`, `Temporal`).
const JSON_BUILTIN: &str = "JSON";

/// Prelude types that exist for the type system but that an agent never writes
/// by name: the receiver type of the `console` global, an options bag, regex
/// match results, and the iteration protocol. Filtered out of the catalog.
const SUPPORTING_TYPES: &[&str] = &[
    "Console",
    "Base64Options",
    "RegExpMatchArray",
    "RegExpExecArray",
    "Iterator",
    "Iterable",
    "IteratorResult",
    "IteratorYieldResult",
    "IteratorReturnResult",
    // Declared for front ends. The checker does not bind these names.
    "Function",
    "JSON",
];

fn is_headline_type(name: &str) -> bool {
    !name.contains('#')                   // flattened namespace member (`Temporal#Instant`)
        && !name.ends_with("Constructor") // `new`/static plumbing, folded into its base
        && !SUPPORTING_TYPES.contains(&name)
}

/// The catalog of built-ins an agent can reference — see [`Builtins`].
pub fn builtins() -> Builtins {
    let defs = builtin_package_declaration();
    // `defs.types`/`namespaces` are `BTreeMap`s, so keys arrive sorted.
    let mut types: Vec<String> = defs
        .types
        .keys()
        .filter(|n| is_headline_type(n))
        .cloned()
        .collect();
    types.push("Record".into());
    types.sort();
    let mut namespaces: Vec<String> = defs.namespaces.keys().cloned().collect();
    namespaces.push(JSON_BUILTIN.to_string());
    namespaces.sort();
    Builtins { types, namespaces }
}

/// `.d.subm` declarations for a single built-in (`Array`, `Temporal`, `JSON`, …),
/// or `None` if `name` isn't one. Accepts a dotted member path
/// (`Temporal.Instant`) as well as a plain name — see [`builtin_lookup`].
pub fn builtin_docs(name: &str) -> Option<String> {
    match builtin_lookup(name) {
        BuiltinLookup::Found(declarations) => Some(declarations),
        BuiltinLookup::UnknownMember { .. } | BuiltinLookup::Unknown => None,
    }
}

/// Why resolving a built-in name succeeded or failed. The distinction matters
/// to callers: an unresolvable *member* can name the members that do exist,
/// which turns a dead end into a one-edit repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuiltinLookup {
    /// Rendered `.d.subm` declarations for the resolved name.
    Found(String),
    /// `path` resolved, but it has no member called `member`.
    UnknownMember {
        path: String,
        member: String,
        members: Vec<String>,
    },
    /// The leading segment names no built-in at all.
    Unknown,
}

/// Resolve a built-in name, which may be a dotted path into a namespace
/// (`Temporal.Instant`, `Temporal.Now.instant`, `Math.max`, `Array.isArray`).
///
/// A plain name renders exactly as it always has. A dotted path renders only
/// the member slice, wrapped in its enclosing `namespace` chain — the
/// declarations refer to each other by qualified name (`Temporal.Instant`), so
/// an unwrapped slice would teach `Instant.from(...)` instead of
/// `Temporal.Instant.from(...)`.
pub fn builtin_lookup(name: &str) -> BuiltinLookup {
    // `#` is the internal namespace-flattening separator (`Temporal#Instant`);
    // it's never part of the surface an agent names.
    if name.contains('#') {
        return BuiltinLookup::Unknown;
    }
    // A trailing or doubled dot is a typo the path walk can absorb rather than
    // reject (see the forgiveness principle in AGENTS.md).
    let segments: Vec<&str> = name.split('.').filter(|s| !s.is_empty()).collect();
    let Some((head, rest)) = segments.split_first() else {
        return BuiltinLookup::Unknown;
    };

    if head.eq_ignore_ascii_case("Record") && rest.is_empty() {
        return BuiltinLookup::Found("/** Record<K, V> accepts string, number, enum, literal-union, and template-pattern keys. With K = string, reads return V | undefined and writes require V. Finite literal keys are all required. Equivalent open syntax: { [key: string]: V }. */\ntype Record<K extends string | number, V> = { [P in K]: V };\n".into());
    }
    let defs = builtin_package_declaration();
    if let Some(canonical) = resolve_ignore_case(defs.namespaces.keys(), head) {
        return walk_namespace(&canonical, &defs.namespaces[&canonical], rest);
    }

    let Some(canonical) = resolve_type_key(&defs.types, head) else {
        return BuiltinLookup::Unknown;
    };
    match rest {
        [] => {
            let mut out = String::new();
            render_type_with_ctor(&mut out, &defs.types, &canonical, "");
            BuiltinLookup::Found(out.trim_end().to_string())
        }
        [member, deeper @ ..] => resolve_type_member(&defs.types, &canonical, member, deeper),
    }
}

/// Walk `rest` down from the namespace `head`, which is already resolved.
fn walk_namespace<'a>(head: &str, head_ns: &'a NamespaceSymbol, rest: &[&str]) -> BuiltinLookup {
    let mut chain: Vec<String> = vec![head.to_string()];
    let mut ns: &'a NamespaceSymbol = head_ns;

    for (idx, seg) in rest.iter().enumerate() {
        let tail = &rest[idx + 1..];

        if let Some(canonical) = resolve_ignore_case(ns.namespaces.keys(), seg) {
            let sub = &ns.namespaces[&canonical];
            if tail.is_empty() {
                let mut body = String::new();
                render_namespace(&mut body, &canonical, sub, "");
                return found_in(&chain, &body);
            }
            chain.push(canonical);
            ns = sub;
            continue;
        }

        if let Some(canonical) = resolve_type_key(&ns.types, seg) {
            if tail.is_empty() {
                let mut body = String::new();
                render_namespace_member(&mut body, ns, &canonical);
                return found_in(&chain, &body);
            }
            // The type name stays off `chain`: a type is not a namespace, and
            // the rendered stub already names the interface the member hangs off.
            return match resolve_type_member(&ns.types, &canonical, tail[0], &tail[1..]) {
                BuiltinLookup::Found(body) => found_in(&chain, &body),
                miss => qualify(&chain, miss),
            };
        }

        if let Some(canonical) = resolve_ignore_case(ns.values.keys(), seg) {
            if tail.is_empty() {
                let sym = &ns.values[&canonical];
                let mut body = String::new();
                render_value_with_doc(&mut body, &canonical, &sym.kind, "", DocAudience::Author);
                return found_in(&chain, &body);
            }
            // A value is a leaf: it has no members to walk into.
            chain.push(canonical);
            return BuiltinLookup::UnknownMember {
                path: chain.join("."),
                member: tail.join("."),
                members: Vec::new(),
            };
        }

        return BuiltinLookup::UnknownMember {
            path: chain.join("."),
            member: (*seg).to_string(),
            members: namespace_member_names(ns),
        };
    }

    let mut out = String::new();
    render_namespace(&mut out, head, head_ns, "");
    BuiltinLookup::Found(out.trim_end().to_string())
}

/// Resolve `member` on the type `type_name`, checking the interface itself and
/// then its `*Constructor` (the `new`/static side, where `Array.isArray` lives).
fn resolve_type_member(
    types: &BTreeMap<String, TypeSymbol>,
    type_name: &str,
    member: &str,
    deeper: &[&str],
) -> BuiltinLookup {
    if !deeper.is_empty() {
        return BuiltinLookup::UnknownMember {
            path: format!("{type_name}.{member}"),
            member: deeper.join("."),
            members: Vec::new(),
        };
    }
    let ctor = format!("{type_name}Constructor");
    for owner in [type_name, ctor.as_str()] {
        let Some(sym) = types.get(owner) else {
            continue;
        };
        if let Some(body) = render_type_member(owner, &sym.kind, member) {
            return BuiltinLookup::Found(body.trim_end().to_string());
        }
    }
    BuiltinLookup::UnknownMember {
        path: type_name.to_string(),
        member: member.to_string(),
        members: type_member_names(types, type_name),
    }
}

/// Render the slice of `ns` named `canonical`: the namespace's own binding for
/// the name, the interface, and its `*Constructor`.
///
/// Deliberately not [`render_type_with_ctor`] — that synthesises its own
/// `const <name>: <name>Constructor;` line, which inside a namespace both
/// duplicates the namespace's existing binding and drops the qualification
/// (`Temporal.InstantConstructor`) that binding carries.
fn render_namespace_member(out: &mut String, ns: &NamespaceSymbol, canonical: &str) {
    if let Some(sym) = ns.values.get(canonical) {
        render_value_with_doc(out, canonical, &sym.kind, "", DocAudience::Author);
    }
    if let Some(sym) = ns.types.get(canonical) {
        push_doc(out, type_doc(&sym.kind), "");
        render_type(out, canonical, sym, "");
    }
    let ctor = format!("{canonical}Constructor");
    if let Some(sym) = ns.types.get(&ctor) {
        push_doc(out, type_doc(&sym.kind), "");
        render_type(out, &ctor, sym, "");
    }
}

/// One method or property of an interface, rendered inside a stub of its owner
/// so the reader sees which type the member hangs off.
fn render_type_member(owner: &str, kind: &TypeKind, member: &str) -> Option<String> {
    if let TypeKind::Class { .. } = kind {
        return render_class_member(owner, kind, member);
    }
    let TypeKind::Interface {
        generics,
        methods,
        properties,
        ..
    } = kind
    else {
        return None;
    };
    let mut body = String::new();
    if let Some(name) = resolve_ignore_case(properties.keys(), member) {
        let prop = &properties[&name];
        push_doc(&mut body, &prop.doc, "  ");
        let ro = if prop.readonly { "readonly " } else { "" };
        let opt = if prop.optional && methods.get(&name).is_none_or(|method| method.optional) {
            "?"
        } else {
            ""
        };
        let ty = methods.get(&name).map_or_else(
            || prop.ty.to_string(),
            |method| ts_callable_property_type(method, &prop.ty),
        );
        let name = member_name(&name);
        let _ = writeln!(body, "  {ro}{name}{opt}: {ty};");
    } else {
        let name = resolve_ignore_case(methods.keys(), member)?;
        let m = &methods[&name];
        for m in m.signatures() {
            push_doc(&mut body, &m.doc, "  ");
            let optional = if m.optional { "?" } else { "" };
            let name = method_name(&name);
            let ret = doc_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
            let _ = writeln!(
                body,
                "  {name}{optional}{}({}): {ret};",
                generics_str(&m.generics),
                params_str(&m.params, m.doc.as_ref()),
            );
        }
    }
    Some(format!(
        "interface {owner}{} {{\n{body}}}\n",
        generics_str(generics)
    ))
}

/// One public member of a class, rendered inside a stub of its owner. Mirrors
/// the visibility filtering of the full class rendering: a private member is
/// not part of the surface an agent can call, so it stays unresolvable.
fn render_class_member(owner: &str, kind: &TypeKind, member: &str) -> Option<String> {
    let TypeKind::Class {
        generics,
        fields,
        methods,
        method_visibility,
        statics,
        static_visibility,
        static_fields,
        static_accessors,
        ..
    } = kind
    else {
        return None;
    };
    let mut body = String::new();
    if let Some(name) = resolve_ignore_case(static_fields.keys(), member)
        .filter(|n| static_fields[n].visibility != crate::Visibility::Private)
    {
        let field = &static_fields[&name];
        push_doc(&mut body, &field.doc, "  ");
        let ro = if field.readonly { "readonly " } else { "" };
        let name = member_name(&name);
        let _ = writeln!(body, "  static {ro}{name}: {};", field.ty);
    } else if let Some(name) = resolve_ignore_case(
        static_accessors
            .iter()
            .filter(|sa| member_modifier(sa.visibility, sa.accessor.private_name()).is_some())
            .map(|sa| sa.accessor.name()),
        member,
    ) {
        render_class_static_accessors(
            &mut body,
            static_accessors
                .iter()
                .filter(|sa| sa.accessor.name() == name),
            "  ",
            DocAudience::Author,
            ToString::to_string,
        );
    } else if let Some(name) = resolve_ignore_case(statics.keys(), member)
        .filter(|n| static_visibility.get(n) != Some(&crate::Visibility::Private))
    {
        let m = &statics[&name];
        let name = member_name(&name);
        for m in m.signatures() {
            push_doc(&mut body, &m.doc, "  ");
            let ret = doc_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
            let _ = writeln!(
                body,
                "  static {name}{}({}): {ret};",
                generics_str(&m.generics),
                params_str(&m.params, m.doc.as_ref()),
            );
        }
    } else if let Some(name) = resolve_ignore_case(fields.keys(), member)
        .filter(|n| fields[n].visibility != crate::Visibility::Private)
    {
        let field = &fields[&name];
        push_doc(&mut body, &field.doc, "  ");
        let ro = if field.readonly { "readonly " } else { "" };
        let opt = if field.optional { "?" } else { "" };
        let name = member_name(&name);
        let _ = writeln!(body, "  {ro}{name}{opt}: {};", field.ty);
    } else {
        let name = resolve_ignore_case(methods.keys(), member)
            .filter(|n| method_visibility.get(n) != Some(&crate::Visibility::Private))?;
        let m = &methods[&name];
        let name = member_name(&name);
        for m in m.signatures() {
            push_doc(&mut body, &m.doc, "  ");
            let optional = if m.optional { "?" } else { "" };
            let ret = doc_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
            let _ = writeln!(
                body,
                "  {name}{optional}{}({}): {ret};",
                generics_str(&m.generics),
                params_str(&m.params, m.doc.as_ref()),
            );
        }
    }
    Some(format!(
        "{} {owner}{} {{\n{body}}}\n",
        class_keyword(kind),
        generics_str(generics)
    ))
}

/// Members an agent can name on `type_name`, including its `*Constructor` side.
fn type_member_names(types: &BTreeMap<String, TypeSymbol>, type_name: &str) -> Vec<String> {
    let ctor = format!("{type_name}Constructor");
    let mut names: Vec<String> = [type_name, ctor.as_str()]
        .iter()
        .filter_map(|owner| types.get(*owner))
        .flat_map(|sym| match &sym.kind {
            TypeKind::Interface {
                methods,
                properties,
                ..
            } => properties
                .keys()
                .chain(methods.keys())
                .cloned()
                .collect::<Vec<_>>(),
            // Private members are not part of the surface an agent can call, so
            // naming them here would offer a repair the typechecker rejects.
            TypeKind::Class {
                fields,
                methods,
                method_visibility,
                statics,
                static_visibility,
                static_fields,
                static_accessors,
                ..
            } => static_fields
                .iter()
                .filter(|(_, f)| f.visibility != crate::Visibility::Private)
                .map(|(n, _)| n.as_str())
                .chain(
                    static_accessors
                        .iter()
                        .filter(|sa| {
                            member_modifier(sa.visibility, sa.accessor.private_name()).is_some()
                        })
                        .map(|sa| sa.accessor.name()),
                )
                .chain(
                    statics
                        .keys()
                        .filter(|n| static_visibility.get(*n) != Some(&crate::Visibility::Private))
                        .map(String::as_str),
                )
                .chain(
                    fields
                        .iter()
                        .filter(|(_, f)| f.visibility != crate::Visibility::Private)
                        .map(|(n, _)| n.as_str()),
                )
                .chain(
                    methods
                        .keys()
                        .filter(|n| method_visibility.get(*n) != Some(&crate::Visibility::Private))
                        .map(String::as_str),
                )
                .map(str::to_string)
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Members an agent can name on `ns`, with the `*Constructor` plumbing folded
/// away — the namespace binds each constructor to its base name already.
fn namespace_member_names(ns: &NamespaceSymbol) -> Vec<String> {
    let mut names: Vec<String> = ns
        .values
        .keys()
        .chain(ns.types.keys())
        .chain(ns.namespaces.keys())
        .filter(|n| !n.ends_with("Constructor"))
        .cloned()
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Find the type key matching `name`, accepting the base name of a
/// `*Constructor` entry so `Instant` resolves when only `InstantConstructor`
/// is declared.
fn resolve_type_key(types: &BTreeMap<String, TypeSymbol>, name: &str) -> Option<String> {
    resolve_ignore_case(types.keys(), name).or_else(|| {
        resolve_ignore_case(types.keys(), &format!("{name}Constructor"))
            .map(|c| c.trim_end_matches("Constructor").to_string())
    })
}

/// Wrap a rendered member slice in its enclosing `namespace` chain.
fn found_in(chain: &[String], body: &str) -> BuiltinLookup {
    let mut out = body.trim_end().to_string();
    for name in chain.iter().rev() {
        out = format!("namespace {name} {{\n{}\n}}", indent_block(&out, "  "));
    }
    BuiltinLookup::Found(out)
}

/// Re-anchor a miss reported against a bare type name onto its full path.
fn qualify(chain: &[String], miss: BuiltinLookup) -> BuiltinLookup {
    match miss {
        BuiltinLookup::UnknownMember {
            path,
            member,
            members,
        } if !chain.is_empty() => BuiltinLookup::UnknownMember {
            path: format!("{}.{path}", chain.join(".")),
            member,
            members,
        },
        other => other,
    }
}

/// How a discovery surface should answer one name, once the stdlib and
/// built-in catalogs have both been consulted.
///
/// The server layers `@mcp/*` and registry packages on top; those live in
/// crates that depend on this one, so they cannot be resolved from here.
pub enum Resolution {
    /// An importable stdlib module.
    Module(ModuleDoc),
    /// A language built-in, always in scope without an `import`.
    Builtin { name: String, declarations: String },
    /// The head resolved but the member did not.
    UnknownMember {
        path: String,
        member: String,
        members: Vec<String>,
    },
    /// Neither catalog knows the name.
    Unknown,
}

/// Try `name` as a stdlib module, then as a built-in. Every discovery surface
/// runs this same ladder so MCP, REST, and the CLI reach the same answer.
pub fn resolve(name: &str) -> Resolution {
    Stdlib::core().resolve(name)
}

/// A did-you-mean candidate for a name that resolved nowhere, drawn from the
/// stdlib and built-in catalogs plus any `extra` names the caller can see
/// (`@mcp/*`, registry packages).
///
/// Two things bare edit distance cannot do on its own: a dotted name fails on
/// its head segment, and a package named without its scheme (`http` for
/// `submilli:http`) sits far outside any sane threshold.
/// Globals this language deliberately omits, each pointing at what replaces it.
/// Edit distance cannot find these — `Date` is nearer `Math` than `Temporal` —
/// and an LLM carrying JS habits reaches for them by name, so the redirect is
/// the difference between a dead end and the right answer.
const OMITTED_GLOBALS: &[(&str, &str)] = &[("Date", "Temporal")];

pub fn suggest(name: &str, extra: &[String]) -> Option<String> {
    suggest_filtered(name, extra, |_| true)
}

/// Suggest only names visible to the caller, retaining built-in corrections.
pub fn suggest_filtered(
    name: &str,
    extra: &[String],
    visible: impl Fn(&str) -> bool,
) -> Option<String> {
    Stdlib::core().suggest_filtered(name, extra, visible)
}

/// The part of a package name after its scheme or scope: `submilli:http` and
/// `@mcp/linear` reduce to `http` and `linear`.
fn name_tail(name: &str) -> &str {
    let after_scheme = name.rsplit_once(':').map_or(name, |(_, t)| t);
    after_scheme
        .rsplit_once('/')
        .map_or(after_scheme, |(_, t)| t)
}

/// A summary-only entry in the "here is what exists" listing a zero-hit
/// discovery response carries. Never declarations — this is a pointer, not a
/// payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub name: String,
    pub source: String,
    pub description: String,
}

/// A bounded available-package listing.
pub struct Catalog {
    pub entries: Vec<CatalogEntry>,
    /// Entries dropped past [`CATALOG_LIMIT`], reported as a count so the
    /// response stays bounded as the registry grows.
    pub remaining: usize,
}

/// Upper bound on listed entries; the remainder is reported as a count.
pub const CATALOG_LIMIT: usize = 50;

/// Where the language globals live. A zero-hit package search says this rather
/// than folding built-ins into its results, which would teach an agent to
/// write an `import` for a global.
///
/// `fetch_with` names the call the asking surface actually accepts — the tool
/// (`builtins.docs`) or the CLI command (`submilli builtins`). Pointing a CLI
/// user at a tool name they cannot run would be its own dead end.
pub fn builtins_pointer(fetch_with: &str) -> String {
    let head = "Language built-ins (Array, Map, String, Temporal, JSON, …)";
    format!("{head} are always in scope without an import — fetch them with {fetch_with}.")
}

/// A package name asked of a built-ins surface. The forgiveness here is
/// asymmetric on purpose: a built-in asked of `packages.docs` is simply served,
/// because it needs no `import`, while a package needs an `import` the caller
/// still has to write — so this names the call to make rather than hiding that
/// step behind the declarations.
///
/// `fetch_with` is the call the asking surface actually accepts, exactly as in
/// [`builtins_pointer`].
pub fn package_correcting_message(name: &str, fetch_with: &str) -> String {
    format!(
        "`{name}` is a package, not a language built-in. {fetch_with} for its declarations, \
         and write `import ... from \"{name}\"` to use it."
    )
}

/// Source tag for the stdlib modules this crate can see.
pub const SOURCE_STDLIB: &str = "stdlib";

/// The stdlib catalog plus whatever `extra` sources the caller can see, capped.
pub fn catalog(extra: Vec<CatalogEntry>) -> Catalog {
    catalog_filtered(extra, |_| true)
}

/// Filter before applying the catalog limit so omitted counts reflect visibility.
pub fn catalog_filtered(extra: Vec<CatalogEntry>, visible: impl Fn(&str) -> bool) -> Catalog {
    Stdlib::core().catalog_filtered(extra, visible)
}

/// Name the head, then list what it actually has, so the repair is one edit.
pub fn unknown_member_message(path: &str, member: &str, members: &[String]) -> String {
    if members.is_empty() {
        return format!("`{path}` has no member `{member}` — `{path}` has no members.");
    }
    format!(
        "`{path}` has no member `{member}`. Available members of `{path}`: {}.",
        members.join(", ")
    )
}

/// Prose to accompany a built-in served through a package-shaped surface. A
/// `source` tag is a machine field; an agent reading the message still has to
/// be told not to write an `import`.
pub fn builtin_no_import_note(name: &str) -> String {
    format!("`{name}` is a language built-in, always in scope — do not write an `import` for it.")
}

/// Prose for a standard-library module the caller named without its
/// `submilli:` scheme. The asked name is wrong; `canonical` is the only name
/// an import may use. Repeated so a model that copies one mention still copies
/// the real package name.
pub fn bare_name_note(requested: &str, canonical: &str) -> String {
    format!(
        "Wrong package name: `{requested}` does not exist. The package is `{canonical}`. \
         Import `{canonical}` — write `import ... from \"{canonical}\"`. Do not import `{requested}`."
    )
}

/// Several packages share the short name the caller asked for. Name every full
/// name; a single guess would hide the rest.
pub fn ambiguous_bare_name_message(requested: &str, names: &[String]) -> String {
    let listed = names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Wrong package name: `{requested}` does not exist. More than one package has that short name. \
         Import one of these exact names, not `{requested}`: {listed}."
    )
}

fn indent_block(body: &str, pad: &str) -> String {
    body.lines()
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else {
                format!("{pad}{l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn builtin_package_declaration() -> PackageDeclaration {
    let mut defs = prelude_package_declaration();
    // Declared for front ends. The checker rejects `Date`, `new Array(…)`,
    // `Array(…)` and `Error(…)`, so agents and editors are not offered them.
    defs.values.remove("Date");
    defs.types.remove("DateConstructor");
    defs.values
        .retain(|name, _| !crate::runtime::prelude::error::declares_constructor_value(name));
    defs.types
        .retain(|name, _| !crate::runtime::prelude::error::declares_constructor_interface(name));
    if let Some(TypeSymbol {
        kind: TypeKind::Interface {
            call, construct, ..
        },
        ..
    }) = defs.types.get_mut("ArrayConstructor")
    {
        *call = None;
        *construct = None;
    }
    // The predicate of `assert` is also declared for front ends. The checker
    // does not narrow by `assert`, so agents and editors see it return `void`.
    if let Some(crate::ValueSymbol {
        kind: ValueKind::Function { type_predicate, .. },
        ..
    }) = defs.values.get_mut("assert")
    {
        *type_predicate = None;
    }
    let prelude_decl = crate::runtime::prelude::package_declaration();
    for (name, namespace) in prelude_decl.namespaces {
        defs.namespaces.entry(name).or_insert(namespace);
    }
    defs
}

/// Find the key that matches `name` case-insensitively, preferring an exact
/// match so canonical casing always wins when both exist.
fn resolve_ignore_case<S: AsRef<str>>(keys: impl Iterator<Item = S>, name: &str) -> Option<String> {
    let mut fallback = None;
    for key in keys {
        let key = key.as_ref();
        if key == name {
            return Some(key.to_string());
        }
        if fallback.is_none() && key.eq_ignore_ascii_case(name) {
            fallback = Some(key.to_string());
        }
    }
    fallback
}

/// The stdlib modules an agent may import, minus internal plumbing.
fn user_modules(stdlib: Stdlib) -> Vec<PackageDeclaration> {
    stdlib
        .package_declarations()
        .into_iter()
        .filter(|d| d.package_name != INTERNAL_MODULE)
        .collect()
}

/// One-line module summaries — the single source for the stdlib tour shown in
/// `packages.search`/`docs` and (manually mirrored) MVP.md §I.
fn module_description(name: &str) -> &'static str {
    match name {
        "submilli:agents" => {
            "Harness sub-agents: runText(agent, input) and run<T>(agent, input), and list() to discover them."
        }
        "submilli:cost" => "Packages report what their calls cost, so the run's cost includes it.",
        "submilli:crypto" => "Hashing, HMAC, and random bytes.",
        "submilli:csv" => "RFC 4180 CSV parsing, file reading, and serialization.",
        "submilli:code" => {
            "Workspace tools: numbered reads, search, glob, tree, anchored edits and unified diffs."
        }
        "submilli:embedding" => {
            "Remote text embeddings: embed batches into sealed vectors, and models() to discover aliases."
        }
        "submilli:fs" => "Sandbox filesystem: files and directories under the VFS root.",
        "submilli:git" => "Capability-controlled Git repositories in the VFS, with HTTPS remotes.",
        "submilli:http" => "Outbound HTTP requests, and downloads into the filesystem.",
        "submilli:human" => {
            "Ask a person one or more questions, answered with text or choices, and wait durably for the answers."
        }
        "submilli:llm" => {
            "Gated model calls: text/texts for text, call<T>/batch<T> for checked values, and models() to discover them."
        }
        "submilli:secrets" => "Policy-gated access to Blueprint-declared secrets.",
        "submilli:session" => {
            "Session-scoped key-value state and durable package-owned resource cleanup."
        }
        "submilli:skills" => "Harness skills: list(), load(name), and skill.readFile(path).",
        "submilli:url" => "URL parse/build and query-string handling. Pure compute.",
        "submilli:variables" => "Immutable Blueprint/session configuration for packages.",
        "submilli:uuid" => "UUID v4/v7 generation and validation.",
        "submilli:ws" => "Single-shot durable WebSocket RPC exchanges.",
        _ => "",
    }
}

fn matches_query(defs: &PackageDeclaration, q: &str) -> bool {
    if q.is_empty() {
        return true;
    }
    let in_symbols = defs
        .values
        .keys()
        .chain(defs.types.keys())
        .any(|k| k.to_lowercase().contains(q));
    defs.package_name.to_lowercase().contains(q)
        || module_description(&defs.package_name)
            .to_lowercase()
            .contains(q)
        || in_symbols
}

/// Render a module's exports as `.d.subm`-style declarations. Public so an
/// embedder can render dynamically-built packages (e.g. `@mcp/<server>`) the same
/// way the stdlib docs render.
pub fn render_declarations(defs: &PackageDeclaration) -> String {
    render_declarations_for(defs, DocAudience::Author)
}

/// Render directly from the declaration's documentation metadata, omitting
/// capability bindings for agents without changing the declaration itself.
pub fn render_declarations_for(defs: &PackageDeclaration, audience: DocAudience) -> String {
    let defs = with_public_type_names(defs);
    let defs = defs.as_ref();
    let mut out = String::new();
    for (name, sym) in &defs.values {
        render_value_with_doc(&mut out, name, &sym.kind, "", audience);
        if sym.type_only {
            let _ = writeln!(out, "export type {{ {name} }};\n");
        }
    }
    for (name, sym) in &defs.types {
        push_doc_for(&mut out, type_doc(&sym.kind), "", audience);
        render_type_for(&mut out, name, sym, "", audience, true);
    }
    out.trim_end().to_string()
}

/// Render a selected package surface, including qualified namespace members.
pub fn render_selected_declarations(defs: &PackageDeclaration) -> String {
    enum Part<'a> {
        Namespace(&'a str, &'a NamespaceSymbol, usize),
        Close(usize),
    }
    let defs = with_public_type_names(defs);
    let mut top = defs.as_ref().clone();
    // Namespace types are mirrored in the top-level map for type lookup.
    top.types.retain(|name, _| !name.contains('.'));
    let mut out = render_declarations_for(&top, DocAudience::Agent);
    let mut pending: Vec<_> = defs
        .namespaces
        .iter()
        .rev()
        .map(|(name, ns)| Part::Namespace(name, ns, 0))
        .collect();
    while let Some(part) = pending.pop() {
        match part {
            Part::Close(depth) => {
                let _ = writeln!(out, "{}}}", "  ".repeat(depth));
            }
            Part::Namespace(name, ns, depth) => {
                if ns.values.is_empty() && ns.types.is_empty() && ns.namespaces.is_empty() {
                    continue;
                }
                let indent = "  ".repeat(depth);
                let _ = writeln!(out, "\n{indent}namespace {name} {{");
                let inner = format!("{indent}  ");
                for (name, value) in &ns.values {
                    render_value_with_doc(&mut out, name, &value.kind, &inner, DocAudience::Agent);
                }
                for (name, symbol) in &ns.types {
                    push_doc_for(&mut out, type_doc(&symbol.kind), &inner, DocAudience::Agent);
                    render_type_for(&mut out, name, symbol, &inner, DocAudience::Agent, false);
                }
                pending.push(Part::Close(depth));
                pending.extend(
                    ns.namespaces
                        .iter()
                        .rev()
                        .map(|(name, ns)| Part::Namespace(name, ns, depth + 1)),
                );
            }
        }
    }
    out.trim().to_owned()
}

/// `defs` with each reference to a type it exports under another name, as in
/// `export { Res as Result } from "./model"`, renamed to that public name. A
/// reference records the name its declaring module gave the type, which the
/// package's readers can't import.
///
/// Like [`rendered_type_references`], this walks the serialized form, where
/// every by-name `Type` carries its declaring symbol's `mangled` name. A
/// declaration that won't round-trip renders under its source names.
pub(crate) fn with_public_type_names(defs: &PackageDeclaration) -> Cow<'_, PackageDeclaration> {
    // Collect every public export name for any mangled type that has at least
    // one aliased export (a name differing from its declaring module's symbol).
    let mut has_alias: BTreeSet<&str> = BTreeSet::new();
    for (name, symbol) in &defs.types {
        if symbol.mangled_name != crate::mangle::package_symbol(&defs.package_name, name) {
            has_alias.insert(symbol.mangled_name.as_str());
        }
    }
    if has_alias.is_empty() {
        return Cow::Borrowed(defs);
    }
    let mut public: BTreeMap<&str, Vec<(&str, bool)>> = BTreeMap::new();
    for (name, symbol) in &defs.types {
        if has_alias.contains(symbol.mangled_name.as_str()) {
            public
                .entry(symbol.mangled_name.as_str())
                .or_default()
                .push((name.as_str(), symbol.type_only));
        }
    }
    rename_type_references(defs, |mangled, current| {
        // Keep whichever exported name the reference already uses; otherwise
        // prefer a non-type-only, valid-identifier export over a disallowed or
        // type-only alias.
        let names = public.get(mangled)?;
        if names.iter().any(|(name, _)| *name == current) {
            return None;
        }
        names
            .iter()
            .copied()
            .min_by_key(|(name, type_only)| exported_type_rank(*type_only, name))
            .map(|(name, _)| name)
    })
}

fn rename_type_references<'a, 'b>(
    defs: &'a PackageDeclaration,
    mut choose_name: impl FnMut(&str, &str) -> Option<&'b str>,
) -> Cow<'a, PackageDeclaration> {
    let Ok(mut value) = serde_json::to_value(defs) else {
        return Cow::Borrowed(defs);
    };
    let mut renamed = false;
    let mut pending = vec![&mut value];
    while let Some(node) = pending.pop() {
        match node {
            serde_json::Value::Object(fields) => {
                let Some(serde_json::Value::String(mangled)) = fields.get("mangled") else {
                    pending.extend(fields.values_mut());
                    continue;
                };
                let mangled = mangled.clone();
                if let Some(serde_json::Value::String(name)) = fields.get_mut("name")
                    && let Some(replacement) = choose_name(&mangled, name)
                    && replacement != name.as_str()
                {
                    *name = replacement.to_string();
                    renamed = true;
                }
                for (key, child) in fields {
                    if key != "mangled" && key != "name" {
                        pending.push(child);
                    }
                }
            }
            serde_json::Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    if !renamed {
        return Cow::Borrowed(defs);
    }
    serde_json::from_value(value).map_or(Cow::Borrowed(defs), Cow::Owned)
}

/// Render editor-facing TypeScript declarations for every stdlib module a
/// package project can import. Each package gets a separate `declare module`
/// block. `submilli:test` is included even though only `build test` makes it
/// importable, and `submilli:security` even though only packages may import
/// it — the editor should complete both; `build check` remains the gate
/// against importing them elsewhere.
pub fn render_stdlib_d_ts() -> String {
    Stdlib::core().render_stdlib_d_ts()
}

/// Render editor-facing TypeScript declarations for `packages`, one
/// `declare module` block each, in the order given.
///
/// A declaration names the types it borrows from another module without
/// saying where they come from, so each block imports them. A borrowed type is
/// matched to its module by the reference's mangled name, not by its text:
/// many modules export a `Page` or an `Item`. `context` holds further modules
/// those types may come from that get no block here, such as the project's
/// own packages.
pub fn render_packages_d_ts(
    packages: &[&PackageDeclaration],
    context: &[&PackageDeclaration],
) -> String {
    Stdlib::core().render_packages_d_ts(packages, context)
}

/// The built-in classes a package's class may extend, such as `Error`, by
/// mangled name. They're globals, so a parent among them needs no import.
fn global_classes() -> BTreeMap<String, String> {
    let defs = builtin_package_declaration();
    defs.types
        .into_iter()
        .filter(|(name, symbol)| {
            matches!(symbol.kind, TypeKind::Class { .. })
                && !is_hidden_prelude_type(&defs.package_name, name)
        })
        .map(|(name, symbol)| (symbol.mangled_name.as_str().to_string(), name))
        .collect()
}

fn editor_stdlib_modules(stdlib: Stdlib) -> Vec<PackageDeclaration> {
    let mut modules = user_modules(stdlib);
    modules.push(crate::stdlib::test::package_declaration());
    modules.push(crate::stdlib::security::package_declaration());
    modules.sort_by(|a, b| a.package_name.cmp(&b.package_name));
    modules
}

/// Where each exported type can be imported from.
struct TypeExporters<'a> {
    /// A type symbol's mangled name, mapped to the type and its module.
    by_mangled: BTreeMap<&'a str, (ExportedType<'a>, &'a str)>,
    /// Each module's exported types by name, for a reference whose mangled
    /// name is the internal-module form of a type the package root re-exports.
    by_module: BTreeMap<&'a str, BTreeMap<&'a str, ExportedType<'a>>>,
}

#[derive(Clone, Copy)]
struct ExportedType<'a> {
    name: &'a str,
    /// A class or enum is a value too, and an import of one conflicts with a
    /// local value of the same name. An interface or alias doesn't.
    is_value: bool,
    type_only: bool,
}

fn exported_type_rank(type_only: bool, name: &str) -> (bool, bool, &str) {
    (type_only, is_disallowed_type_decl_name(name), name)
}

impl<'a> TypeExporters<'a> {
    fn new(modules: impl Iterator<Item = &'a PackageDeclaration>) -> Self {
        let mut by_mangled: BTreeMap<&'a str, (ExportedType<'a>, &'a str)> = BTreeMap::new();
        let mut by_module: BTreeMap<&str, BTreeMap<&str, ExportedType>> = BTreeMap::new();
        for defs in modules {
            let module = defs.package_name.as_str();
            for (name, symbol) in &defs.types {
                let exported = ExportedType {
                    name: name.as_str(),
                    is_value: is_value_bearing_type(&symbol.kind),
                    type_only: symbol.type_only,
                };
                by_mangled
                    .entry(symbol.mangled_name.as_str())
                    .and_modify(|existing| {
                        // Lower rank wins (`!type_only`, valid identifier, name);
                        // later modules win equal-rank ties.
                        if exported_type_rank(exported.type_only, exported.name)
                            <= exported_type_rank(existing.0.type_only, existing.0.name)
                        {
                            *existing = (exported, module);
                        }
                    })
                    .or_insert((exported, module));
                by_module
                    .entry(module)
                    .or_default()
                    .insert(name.as_str(), exported);
            }
        }
        Self {
            by_mangled,
            by_module,
        }
    }

    /// The type a reference points at and its module, if a known module
    /// exports it.
    fn resolve(&self, reference: &TypeReference) -> Option<(ExportedType<'a>, &'a str)> {
        if let Some(&exported) = self.by_mangled.get(reference.mangled.as_str()) {
            return Some(exported);
        }
        let (module, types) = self.by_module.get_key_value(reference.package.as_str())?;
        Some((*types.get(reference.name.as_str())?, module))
    }
}

/// A by-name type as a declaration refers to it: the declaring symbol's
/// mangled name and package, and the name the rendered text uses for it,
/// which is the local name an aliased import gave it.
struct TypeReference {
    mangled: String,
    package: String,
    name: String,
}

/// The imports one `declare module` block needs.
struct BlockImports<'a> {
    /// Keyed by the name the block's text uses, valued by the public name and
    /// module to import it from.
    types: BTreeMap<String, (&'a str, &'a str)>,
    /// Each class parent's mangled name, mapped to the name the block imports
    /// it under.
    parents: BTreeMap<&'a str, String>,
    /// Foreign borrowed types whose reference carried a disallowed declaration
    /// name (e.g. `default`, `string`), mapped from mangled name to the
    /// collision-free local import alias chosen for them.
    renames: BTreeMap<String, String>,
}

/// The imports `defs`'s block needs.
///
/// A type reference is imported under the name the text already uses for it.
/// That name is the package's own if it declares a type of that name, or a
/// value when the borrowed type is a value too (a class or enum); TypeScript
/// keeps a type and a value of one name apart otherwise. Two references that
/// use one local name for different types, which only separate source files
/// can produce, get the first one's import.
///
/// A class's parent records no local name, so the block picks one: the name
/// an import of the same type already has, else its public name, else that
/// name with a numeric suffix that nothing in the block uses.
fn block_imports<'a>(
    defs: &'a PackageDeclaration,
    exporters: &TypeExporters<'a>,
) -> BlockImports<'a> {
    // Canonical local export name for each mangled type `defs` already exposes
    // itself, so a local re-export is never imported back from another module.
    let own_types =
        canonical_local_exports(defs.types.iter().map(|(name, sym)| (name.as_str(), sym)));

    let references = rendered_type_references(defs);
    let referenced_names: BTreeSet<&str> = references
        .iter()
        .map(|reference| reference.name.as_str())
        .collect();
    let mut types: BTreeMap<String, (&str, &str)> = BTreeMap::new();
    let mut renames = BTreeMap::new();

    // Pass 1: register ordinary non-disallowed foreign references first so
    // disallowed aliases and parent imports reuse them and never steal their names.
    for reference in &references {
        if own_types.contains_key(reference.mangled.as_str())
            || is_disallowed_type_decl_name(&reference.name)
        {
            continue;
        }
        let Some((exported, module)) = exporters.resolve(reference) else {
            continue;
        };
        if module != defs.package_name && !declares(defs, &reference.name, exported.is_value) {
            types
                .entry(reference.name.clone())
                .or_insert((exported.name, module));
        }
    }

    // Pass 2: alias foreign references whose local name is a disallowed
    // declaration/type keyword (e.g. `default`, `string`).
    for reference in &references {
        if own_types.contains_key(reference.mangled.as_str())
            || !is_disallowed_type_decl_name(&reference.name)
        {
            continue;
        }
        let Some((exported, module)) = exporters.resolve(reference) else {
            continue;
        };
        if module == defs.package_name {
            continue;
        }
        let local =
            ensure_imported_type(defs, &mut types, &referenced_names, exported.name, module);
        renames.entry(reference.mangled.clone()).or_insert(local);
    }

    // Pass 3: resolve class parents, preferring `defs`'s own local export.
    let mut parents = BTreeMap::new();
    for (mangled, exported, module) in class_parents(defs, exporters) {
        if let Some(own) = own_types.get(mangled) {
            parents.insert(mangled, own.name.to_string());
            continue;
        }
        let local =
            ensure_imported_type(defs, &mut types, &referenced_names, exported.name, module);
        parents.insert(mangled, local);
    }
    BlockImports {
        types,
        parents,
        renames,
    }
}

#[derive(Clone, Copy)]
struct CanonicalExport<'a> {
    name: &'a str,
    type_only: bool,
}

fn canonical_local_exports<'a>(
    types: impl Iterator<Item = (&'a str, &'a TypeSymbol)>,
) -> BTreeMap<&'a str, CanonicalExport<'a>> {
    let mut canonical: BTreeMap<&'a str, CanonicalExport<'a>> = BTreeMap::new();
    for (name, sym) in types {
        let candidate = CanonicalExport {
            name,
            type_only: sym.type_only,
        };
        canonical
            .entry(sym.mangled_name.as_str())
            .and_modify(|existing| {
                if exported_type_rank(candidate.type_only, candidate.name)
                    < exported_type_rank(existing.type_only, existing.name)
                {
                    *existing = candidate;
                }
            })
            .or_insert(candidate);
    }
    canonical
}

fn ensure_imported_type<'a>(
    defs: &PackageDeclaration,
    types: &mut BTreeMap<String, (&'a str, &'a str)>,
    referenced_names: &BTreeSet<&str>,
    public: &'a str,
    module: &'a str,
) -> String {
    if let Some((local, _)) = types
        .iter()
        .find(|(_, target)| **target == (public, module))
    {
        return local.clone();
    }
    let local = free_local_name(defs, types, referenced_names, public);
    types.insert(local.clone(), (public, module));
    local
}

/// Whether `render_ts_value` synthesizes `name` as the local declaration alias
/// (`{raw}_`) for a reserved-word value export in `defs.values`.
fn is_reserved_value_alias(defs: &PackageDeclaration, name: &str) -> bool {
    name.strip_suffix('_')
        .is_some_and(|raw| is_ts_reserved_word(raw) && defs.values.contains_key(raw))
}

/// `public` if the block can import a type under it, else a collision-free
/// legal local alias (`{public}_` / `{public}{n}`) that nothing in the block
/// uses. Each name the block holds rules out at most one suffix, so one past
/// their count is always free.
fn free_local_name(
    defs: &PackageDeclaration,
    imports: &BTreeMap<String, (&str, &str)>,
    referenced_names: &BTreeSet<&str>,
    public: &str,
) -> String {
    let is_free = |name: &str| {
        !is_disallowed_type_decl_name(name)
            && !imports.contains_key(name)
            && !referenced_names.contains(name)
            && !declares(defs, name, true)
            && !is_reserved_value_alias(defs, name)
    };
    if is_free(public) {
        return public.to_string();
    }
    let prefix = if is_disallowed_type_decl_name(public) {
        format!("{public}_")
    } else {
        public.to_string()
    };
    if is_free(&prefix) {
        return prefix;
    }
    let reserved_values = defs
        .values
        .keys()
        .filter(|name| is_ts_reserved_word(name))
        .count();
    let taken = imports
        .len()
        .saturating_add(referenced_names.len())
        .saturating_add(defs.types.len())
        .saturating_add(defs.values.len())
        .saturating_add(reserved_values)
        .saturating_add(defs.namespaces.len());
    (1..=taken.saturating_add(1))
        .map(|suffix| format!("{prefix}{suffix}"))
        .find(|name| is_free(name))
        .unwrap_or_else(|| format!("{prefix}{}", taken.saturating_add(1)))
}

/// Whether `defs` declares `name` itself in a way that would clash with
/// importing a type under it.
fn declares(defs: &PackageDeclaration, name: &str, borrowed_is_value: bool) -> bool {
    defs.types.contains_key(name)
        || (borrowed_is_value
            && (defs.values.contains_key(name) || defs.namespaces.contains_key(name)))
}

/// The parent of each class `defs` exports that extends a known module's
/// class, by mangled name, with that class and its module.
fn class_parents<'a>(
    defs: &'a PackageDeclaration,
    exporters: &TypeExporters<'a>,
) -> Vec<(&'a str, ExportedType<'a>, &'a str)> {
    defs.types
        .values()
        .filter_map(|symbol| match &symbol.kind {
            TypeKind::Class {
                extends: Some(extends),
                ..
            } => {
                let parent = extends.parent.as_str();
                let &(exported, module) = exporters.by_mangled.get(parent)?;
                Some((parent, exported, module))
            }
            _ => None,
        })
        .collect()
}

/// The by-name types the rendered declarations of `defs` mention: in its
/// values, namespaces, and the public surface of its types, which is what
/// `render_ts_declarations` prints. A private function or member doesn't
/// appear in the text, so its types don't count.
///
/// Every by-name `Type` serializes with its declaring symbol's `mangled` name,
/// so walking the serialized form finds them in every signature and member
/// without a visitor over each declaration shape. A reference renders as its
/// name and type arguments only, so the walk goes into `args` and not into an
/// alias's body. A class's parent isn't a `Type`; `class_parents` finds
/// those.
fn rendered_type_references(defs: &PackageDeclaration) -> Vec<TypeReference> {
    let types: BTreeMap<&String, TypeSymbol> = defs
        .types
        .iter()
        .map(|(name, symbol)| (name, public_surface(symbol)))
        .collect();
    collect_type_references(&[
        serde_json::to_value(&defs.values),
        serde_json::to_value(&types),
        serde_json::to_value(&defs.namespaces),
    ])
}

/// The mangled names of the by-name types in `rendered`, as
/// [`rendered_type_references`] finds them.
pub(crate) fn type_references(
    rendered: &[Result<serde_json::Value, serde_json::Error>],
) -> Vec<String> {
    collect_type_references(rendered)
        .into_iter()
        .map(|reference| reference.mangled)
        .collect()
}

/// The mangled names of the types `symbol`'s public surface mentions,
/// including a class's parent and the interfaces it implements, which are not
/// `Type`s.
pub(crate) fn type_symbol_references(symbol: &TypeSymbol) -> Vec<String> {
    let mut references = type_references(&[serde_json::to_value(public_surface(symbol))]);
    if let TypeKind::Class {
        extends,
        implements,
        ..
    } = &symbol.kind
    {
        references.extend(
            extends
                .iter()
                .map(|extends| extends.parent.as_str().to_string()),
        );
        references.extend(implements.iter().map(|name| name.as_str().to_string()));
    }
    references
}

/// A public/protected static callable exposed on a class directly or via
/// unshadowed local inheritance.
pub enum StaticMember<'a> {
    Method(&'a str, &'a crate::MethodSig),
    Accessor(&'a crate::StaticAccessorSig),
}

/// All exported type symbols in `declaration`, including nested namespaces.
pub fn all_exported_types(declaration: &PackageDeclaration) -> Vec<&TypeSymbol> {
    let mut symbols: Vec<&TypeSymbol> = declaration.types.values().collect();
    let mut pending: Vec<&NamespaceSymbol> = declaration.namespaces.values().collect();
    while let Some(namespace) = pending.pop() {
        symbols.extend(namespace.types.values());
        pending.extend(namespace.namespaces.values());
    }
    symbols
}

/// Map mangled type names to their declarations, preferring exported symbols
/// (`types` and `namespaces`) over `runtime_types` (which clears `statics`).
/// Pass `include_runtime_types = false` when only exported declarations are
/// projected or rendered.
pub fn type_symbols_by_mangled(
    declaration: &PackageDeclaration,
    include_runtime_types: bool,
) -> BTreeMap<&str, &TypeSymbol> {
    let mut by_mangled: BTreeMap<&str, &TypeSymbol> = BTreeMap::new();
    if include_runtime_types {
        for symbol in declaration.runtime_types.values() {
            by_mangled.insert(symbol.mangled_name.as_str(), symbol);
        }
    }
    for symbol in all_exported_types(declaration) {
        by_mangled.insert(symbol.mangled_name.as_str(), symbol);
    }
    by_mangled
}

/// Walk `start` and its local `extends` ancestors, visiting each unshadowed
/// public/protected static method and static accessor once.
///
/// Any non-`#private` static method, static field, or static accessor half
/// on a subclass shadows every static member with that name on ancestors
/// (including the opposite accessor half, matching JS/TS descriptor inheritance),
/// while a getter and setter pair on the same class do not shadow each other.
pub fn walk_unshadowed_statics<'a>(
    start: &'a TypeSymbol,
    by_mangled: &BTreeMap<&'a str, &'a TypeSymbol>,
    mut visit: impl FnMut(&'a TypeSymbol, StaticMember<'a>),
) {
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    let mut seen_names: BTreeSet<&str> = BTreeSet::new();
    let mut current = Some(start);
    while let Some(owner) = current {
        if !visited.insert(owner.mangled_name.as_str()) {
            break;
        }
        let TypeKind::Class {
            statics,
            static_visibility,
            static_fields,
            static_accessors,
            extends,
            ..
        } = &owner.kind
        else {
            break;
        };
        let mut class_names: BTreeSet<&str> = BTreeSet::new();
        for (name, method) in statics {
            if method.private_name {
                continue;
            }
            class_names.insert(name.as_str());
            if !seen_names.contains(name.as_str())
                && static_visibility.get(name) != Some(&crate::Visibility::Private)
            {
                visit(owner, StaticMember::Method(name.as_str(), method));
            }
        }
        for (name, field) in static_fields {
            if !field.private_name {
                class_names.insert(name.as_str());
            }
        }
        for accessor in static_accessors {
            if accessor.accessor.private_name() {
                continue;
            }
            let name = accessor.accessor.name();
            class_names.insert(name);
            if !seen_names.contains(name) && accessor.visibility != crate::Visibility::Private {
                visit(owner, StaticMember::Accessor(accessor));
            }
        }
        seen_names.extend(class_names);
        current = extends
            .as_ref()
            .and_then(|extends| by_mangled.get(extends.parent.as_str()).copied());
    }
}

fn collect_type_references(
    rendered: &[Result<serde_json::Value, serde_json::Error>],
) -> Vec<TypeReference> {
    // A part that won't serialize still renders; it just imports nothing.
    let mut pending: Vec<&serde_json::Value> = rendered.iter().flatten().collect();
    let mut references = Vec::new();
    while let Some(value) = pending.pop() {
        match value {
            serde_json::Value::Object(fields) => {
                let Some(serde_json::Value::String(mangled)) = fields.get("mangled") else {
                    pending.extend(fields.values());
                    continue;
                };
                let text = |key: &str| {
                    fields
                        .get(key)
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string()
                };
                references.push(TypeReference {
                    mangled: mangled.clone(),
                    package: text("package"),
                    name: text("name"),
                });
                pending.extend(fields.get("args"));
            }
            serde_json::Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    references
}

/// `symbol` as `render_ts_type` prints it: a class keeps only its public
/// members.
fn public_surface(symbol: &TypeSymbol) -> TypeSymbol {
    let mut symbol = symbol.clone();
    if let TypeKind::Class {
        fields,
        narrowing_checks,
        methods,
        method_visibility,
        accessors,
        constructor,
        constructor_visibility,
        statics,
        static_visibility,
        static_fields,
        static_accessors,
        ..
    } = &mut symbol.kind
    {
        if *constructor_visibility == crate::Visibility::Private {
            constructor.clear();
        }
        let is_public = |visibility: Option<&crate::Visibility>| {
            visibility != Some(&crate::Visibility::Private)
        };
        accessors.retain(|accessor| {
            !accessor.private_name()
                && is_public(fields.get(accessor.name()).map(|f| &f.visibility))
        });
        static_accessors.retain(|accessor| {
            !accessor.accessor.private_name() && is_public(Some(&accessor.visibility))
        });
        fields.retain(|_, field| is_public(Some(&field.visibility)));
        static_fields.retain(|_, field| is_public(Some(&field.visibility)));
        methods.retain(|name, _| is_public(method_visibility.get(name)));
        statics.retain(|name, _| is_public(static_visibility.get(name)));
        narrowing_checks.clear();
    }
    symbol
}

/// Render editor-facing TypeScript ambient declarations for always-in-scope
/// built-ins.
pub fn render_lib_submilli_d_ts() -> String {
    let defs = builtin_package_declaration();
    let globals = global_classes();
    let parent = |extends: &ClassExtends| {
        let global = globals.get(extends.parent.as_str())?;
        Some(ts_named_type(global, &extends.args))
    };
    let mut out = String::new();
    let prepared = PreparedTsModule::ambient(&defs);
    render_ts_declarations(&mut out, &prepared, "", "declare ", &parent);
    render_ts_compiler_globals(&mut out, &defs);
    let globals_defs = global_functions();
    let globals_prepared = PreparedTsModule::ambient(&globals_defs);
    render_ts_declarations(&mut out, &globals_prepared, "", "declare ", &|_| None);
    out.trim_end().to_string()
}

/// The global functions declared outside the prelude's type surface: the URI
/// functions with the prelude's host ABI, and `parseInt`/`parseFloat` in the
/// number host module.
fn global_functions() -> PackageDeclaration {
    const NAMES: [&str; 6] = [
        "parseInt",
        "parseFloat",
        "encodeURIComponent",
        "encodeURI",
        "decodeURIComponent",
        "decodeURI",
    ];
    let mut globals = PackageDeclaration::with_package(crate::mangle::PRELUDE_PACKAGE);
    let sources = crate::runtime::host_package_declarations()
        .into_iter()
        .chain([crate::runtime::prelude::package_declaration()]);
    for source in sources {
        for symbol in source.values.into_values() {
            if NAMES.contains(&symbol.name.as_str()) {
                globals.values.insert(symbol.name.clone(), symbol);
            }
        }
    }
    globals
}

fn render_ts_compiler_globals(out: &mut String, defs: &PackageDeclaration) {
    if !defs.types.contains_key("Function") {
        out.push_str(
            "interface Function {\n  /** The parameters before the first optional, defaulted or rest one. */\n  readonly length: number;\n}\n\n",
        );
    }
    out.push_str("interface CallableFunction extends Function {}\n\n");
    out.push_str("interface NewableFunction extends Function {}\n\n");
    out.push_str("interface IArguments {}\n\n");
    render_ts_checker_plumbing(out, defs);
}

// Members the TS checker requires structurally but submilli handles
// intrinsically, so the prelude declarations lack them: with `target` ≥
// es2015 `for-of` needs `[Symbol.iterator]()` (submilli's protocol is a
// plain `iterator()` method; arrays iterate at the language level), and
// `arr[i]` needs an index signature. Merged into `Array` and into every
// prelude interface declaring `iterator()`. Users never write these; only
// the checker reads them.
fn render_ts_checker_plumbing(out: &mut String, defs: &PackageDeclaration) {
    // FlatArray's conditional type needs the readonly array target in noLib
    // projects. Numeric indexing gives inference the same element as lib.d.ts.
    let _ = writeln!(
        out,
        "interface ReadonlyArray<T> {{\n  readonly length: number;\n  readonly [index: number]: T;\n  {ARRAY_FLAT_DECLARATION}\n}}\n"
    );
    out.push_str("declare const Symbol: { readonly iterator: unique symbol };\n\n");
    out.push_str(
        "interface Array<T> {\n  [index: number]: T;\n  [Symbol.iterator](): Iterator<T>;\n}\n\n",
    );
    for (name, sym) in &defs.types {
        if let TypeKind::Interface {
            generics, methods, ..
        } = &sym.kind
            && let Some(m) = methods.get("iterator")
        {
            let _ = writeln!(
                out,
                "interface {name}{} {{\n  [Symbol.iterator](): {};\n}}\n",
                ts_interface_generics(name, generics, "declare "),
                ts_type(&m.ret)
            );
        }
    }
}

fn render_declare_module(out: &mut String, defs: &PackageDeclaration) {
    let prepared = PreparedTsModule::for_standalone_module(defs);
    let _ = writeln!(out, "declare module \"{}\" {{", prepared.defs.package_name);
    render_ts_declarations(out, &prepared, "  ", "export ", &|_| None);
    let _ = writeln!(out, "}}\n");
}

/// Prepared module view for `.d.ts` rendering: holds collision-free local
/// names for `type_only` exports whose public names TypeScript forbids on
/// `class`/`enum` declarations, secondary `type_only` aliases that re-export
/// an already-declared local class/enum, local names for type-only values that
/// share a name with an import, and the occupied identifier set.
struct PreparedTsModule<'a> {
    defs: Cow<'a, PackageDeclaration>,
    local_type_names: BTreeMap<String, String>,
    local_value_names: BTreeMap<String, String>,
    reexported_aliases: BTreeMap<String, String>,
    occupied: BTreeSet<String>,
}

impl<'a> PreparedTsModule<'a> {
    fn ambient(defs: &'a PackageDeclaration) -> Self {
        let occupied = if defs.types.is_empty() {
            BTreeSet::new()
        } else {
            module_occupied_names(defs, std::iter::empty())
        };
        Self {
            defs: Cow::Borrowed(defs),
            local_type_names: BTreeMap::new(),
            local_value_names: BTreeMap::new(),
            reexported_aliases: BTreeMap::new(),
            occupied,
        }
    }

    fn for_standalone_module(defs: &'a PackageDeclaration) -> Self {
        Self::build(defs, std::iter::empty(), &BTreeMap::new())
    }

    fn for_module(defs: &'a PackageDeclaration, imports: &BlockImports<'_>) -> Self {
        Self::build(
            defs,
            imports.types.keys().map(String::as_str),
            &imports.renames,
        )
    }

    fn build<'b>(
        defs: &'a PackageDeclaration,
        imported_names: impl Iterator<Item = &'b str>,
        imported_renames: &BTreeMap<String, String>,
    ) -> Self {
        let imported_names: BTreeSet<&str> = imported_names.collect();
        let mut occupied = module_occupied_names(defs, imported_names.iter().copied());

        // `export type { f }` exports every meaning of `f` in the block, so a
        // value declared under an imported type's name would export that type.
        let mut local_value_names = BTreeMap::new();
        for (name, sym) in &defs.values {
            if sym.type_only && imported_names.contains(name.as_str()) && !is_ts_reserved_word(name)
            {
                let local = free_declared_name(name, &occupied);
                occupied.insert(local.clone());
                local_value_names.insert(name.clone(), local);
            }
        }

        // Pick one canonical declaration per mangled value-bearing type so dual
        // exports (`export class Base` + `export type { Base as default }`) emit
        // one class/enum and keep a single nominal identity.
        let canonical_by_mangled = canonical_local_exports(
            defs.types
                .iter()
                .filter(|(_, sym)| is_value_bearing_type(&sym.kind))
                .map(|(name, sym)| (name.as_str(), sym)),
        );

        let mut local_type_names = BTreeMap::new();
        for canon in canonical_by_mangled.values() {
            if canon.type_only
                && (is_disallowed_type_decl_name(canon.name)
                    || is_reserved_value_alias(defs, canon.name))
            {
                let local = free_declared_name(canon.name, &occupied);
                occupied.insert(local.clone());
                local_type_names.insert(canon.name.to_string(), local);
            }
        }

        let mut reexported_aliases = BTreeMap::new();
        for (name, sym) in &defs.types {
            if !sym.type_only || !is_value_bearing_type(&sym.kind) {
                continue;
            }
            let Some(canon) = canonical_by_mangled.get(sym.mangled_name.as_str()) else {
                continue;
            };
            if canon.name != name.as_str() {
                let target = local_type_names
                    .get(canon.name)
                    .map_or(canon.name, String::as_str);
                reexported_aliases.insert(name.clone(), target.to_string());
            }
        }

        if local_type_names.is_empty()
            && reexported_aliases.is_empty()
            && imported_renames.is_empty()
        {
            return Self {
                defs: Cow::Borrowed(defs),
                local_type_names,
                local_value_names,
                reexported_aliases,
                occupied,
            };
        }

        // Covers internal-name references for symbols exported only under
        // disallowed names (or via callers that did not run `with_public_type_names`).
        let fallback_by_mangled: BTreeMap<&str, &str> = canonical_by_mangled
            .iter()
            .filter_map(|(&mangled, canon)| {
                local_type_names
                    .get(canon.name)
                    .map(|local| (mangled, local.as_str()))
            })
            .collect();

        let rewritten = rename_type_references(defs, |mangled, current_name| {
            if is_disallowed_type_decl_name(current_name)
                && let Some(local) = imported_renames.get(mangled)
            {
                return Some(local.as_str());
            }
            if defs
                .types
                .get(current_name)
                .is_some_and(|sym| sym.mangled_name.as_str() == mangled)
            {
                if let Some(target) = reexported_aliases.get(current_name) {
                    return Some(target.as_str());
                }
                if let Some(local) = local_type_names.get(current_name) {
                    return Some(local.as_str());
                }
            }
            fallback_by_mangled.get(mangled).copied()
        });

        Self {
            defs: rewritten,
            local_type_names,
            local_value_names,
            reexported_aliases,
            occupied,
        }
    }

    fn local_type_name<'b>(&'b self, name: &'b str, mangled: &crate::MangledName) -> &'b str {
        if self
            .defs
            .types
            .get(name)
            .is_some_and(|sym| sym.mangled_name == *mangled)
        {
            if let Some(target) = self.reexported_aliases.get(name) {
                return target.as_str();
            }
            if let Some(local) = self.local_type_names.get(name) {
                return local.as_str();
            }
        }
        name
    }
}

/// `class_parent` renders a class's `extends` target, or declines, in which
/// case the class renders without one.
fn render_ts_declarations(
    out: &mut String,
    prepared: &PreparedTsModule<'_>,
    indent: &str,
    export_prefix: &str,
    class_parent: &dyn Fn(&ClassExtends) -> Option<String>,
) {
    let defs = prepared.defs.as_ref();
    for (name, sym) in &defs.values {
        if is_hidden_prelude_value(&defs.package_name, name) {
            continue;
        }
        push_doc(out, value_doc(&sym.kind), indent);
        let local_name = prepared.local_value_names.get(name).cloned();
        render_ts_value(out, name, local_name, sym, indent, export_prefix);
    }
    // Only the runtime's own modules pair a type with an `XConstructor`
    // interface for its static side; in a package they're two ordinary types.
    let pairs_constructors = defs.package_name.starts_with("submilli:");
    for (name, sym) in &defs.types {
        if is_hidden_prelude_type(&defs.package_name, name) {
            continue;
        }
        if pairs_constructors && name.ends_with("Constructor") {
            continue;
        }
        if export_prefix == "export "
            && let Some(target) = prepared.reexported_aliases.get(name)
        {
            let _ = writeln!(out, "{indent}export type {{ {target} as {name} }};\n");
            continue;
        }
        let parent = match &sym.kind {
            TypeKind::Class {
                extends: Some(extends),
                ..
            } => class_parent(extends),
            _ => None,
        };
        if pairs_constructors && defs.types.contains_key(&format!("{name}Constructor")) {
            render_ts_type_with_ctor(
                out,
                &defs.values,
                &defs.types,
                name,
                indent,
                export_prefix,
                parent.as_deref(),
            );
        } else {
            if !matches!(sym.kind, TypeKind::Interface { .. }) {
                push_doc(out, type_doc(&sym.kind), indent);
            }
            let declared_name = prepared
                .local_type_names
                .get(name)
                .map_or(name.as_str(), String::as_str);
            render_ts_type(
                out,
                name,
                declared_name,
                sym,
                indent,
                export_prefix,
                parent.as_deref(),
                &prepared.occupied,
            );
        }
    }
    for (name, ns) in &defs.namespaces {
        render_ts_namespace(out, name, ns, indent, export_prefix);
    }
}

/// Names already taken inside a rendered `declare module` block, including
/// imported type bindings and local aliases generated for reserved-word values.
fn module_occupied_names<'a>(
    defs: &PackageDeclaration,
    imported_names: impl Iterator<Item = &'a str>,
) -> BTreeSet<String> {
    let mut occupied: BTreeSet<String> = defs
        .types
        .keys()
        .cloned()
        .chain(defs.values.keys().cloned())
        .chain(defs.namespaces.keys().cloned())
        .chain(imported_names.map(str::to_owned))
        .chain(
            rendered_type_references(defs)
                .into_iter()
                .map(|reference| reference.name),
        )
        .collect();
    for name in defs.values.keys() {
        if is_ts_reserved_word(name) {
            occupied.insert(format!("{name}_"));
        }
    }
    occupied
}

fn free_declared_name(name: &str, occupied: &BTreeSet<String>) -> String {
    let base = format!("{name}_");
    if !occupied.contains(&base) {
        return base;
    }
    let mut suffix = 1usize;
    loop {
        let candidate = format!("{base}{suffix}");
        if !occupied.contains(&candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn is_hidden_prelude_value(package_name: &str, name: &str) -> bool {
    package_name == crate::mangle::PRELUDE_PACKAGE
        && (name.starts_with("string_")
            || matches!(
                name,
                "string_concat" | "string_eq" | "string_length" | "string_cmp"
            ))
}

fn is_hidden_prelude_type(package_name: &str, name: &str) -> bool {
    package_name == crate::mangle::PRELUDE_PACKAGE && name.contains('#')
}

/// `local_name` is the name to declare the value under, when it can't be
/// `name`. A reserved word gets one here.
fn render_ts_value(
    out: &mut String,
    name: &str,
    local_name: Option<String>,
    sym: &crate::ValueSymbol,
    indent: &str,
    export_prefix: &str,
) {
    let kind = &sym.kind;
    let exported = export_prefix == "export ";
    let local_name =
        local_name.or_else(|| (exported && is_ts_reserved_word(name)).then(|| format!("{name}_")));
    // As for a class, `export type { name }` gives consumers `typeof name`
    // without the value.
    let type_only_export = exported && sym.type_only;
    let declared_name = local_name.as_deref().unwrap_or(name);
    let decl_export_prefix = if local_name.is_some() || type_only_export {
        ""
    } else {
        export_prefix
    };
    match kind {
        ValueKind::Function { .. } => {
            let doc = value_doc(kind).as_ref();
            for sig in kind.function_signatures().unwrap_or_default() {
                let ret = ts_return_type(&sig.params, &sig.ret, sig.predicate.as_ref(), doc);
                let _ = writeln!(
                    out,
                    "{indent}{decl_export_prefix}function {declared_name}{}({}): {ret};",
                    ts_generics(&sig.generics),
                    ts_params_str(&sig.params, doc)
                );
            }
        }
        ValueKind::Let { ty, .. } => {
            let _ = writeln!(
                out,
                "{indent}{decl_export_prefix}let {declared_name}: {};",
                ts_type(ty)
            );
        }
        ValueKind::Const { ty, .. } => {
            let _ = writeln!(
                out,
                "{indent}{decl_export_prefix}const {declared_name}: {};",
                ts_type(ty)
            );
        }
    }
    let export_keyword = if type_only_export {
        "export type"
    } else {
        "export"
    };
    if local_name.is_some() {
        let _ = writeln!(
            out,
            "{indent}{export_keyword} {{ {declared_name} as {name} }};"
        );
    } else if type_only_export {
        let _ = writeln!(out, "{indent}{export_keyword} {{ {name} }};");
    }
    out.push('\n');
}

/// Parsed heritage clauses retain named interface or alias types, even when an
/// alias resolves to an object or intersection. Built-ins may supply a synthetic
/// parent instead of declaring one in their package metadata.
fn interface_parents(
    bases: &[Type],
    synthetic: Option<&str>,
    render: impl Fn(&Type) -> String,
) -> String {
    let mut parents: Vec<_> = bases.iter().map(render).collect();
    if let Some(parent) = synthetic
        && !parents.iter().any(|base| base == parent)
    {
        parents.push(parent.to_string());
    }
    if parents.is_empty() {
        String::new()
    } else {
        format!(" extends {}", parents.join(", "))
    }
}

/// Built-in aliases whose runtime representation would produce a circular
/// editor declaration: utility applications and readonly collection views.
fn utility_declaration(
    name: &str,
    body: &Type,
    identity: &crate::MangledName,
) -> Option<&'static str> {
    match body {
        Type::Readonly(inner) if identity == &crate::mangle::prelude(name) => {
            match inner.as_ref() {
                Type::ClassRef { mangled, .. }
                    if name == "ReadonlyMap" && mangled == &crate::mangle::prelude("Map") =>
                {
                    Some(
                        "type ReadonlyMap<K, V> = Omit<Map<K, V>, \"set\" | \"delete\" | \"clear\" | \"forEach\"> & { forEach(callback: (value: V, key: K, map: ReadonlyMap<K, V>) => void): void };",
                    )
                }
                Type::ClassRef { mangled, .. }
                    if name == "ReadonlySet" && mangled == &crate::mangle::prelude("Set") =>
                {
                    Some(
                        "type ReadonlySet<T> = Omit<Set<T>, \"add\" | \"delete\" | \"clear\" | \"forEach\"> & { forEach(callback: (value: T, value2: T, set: ReadonlySet<T>) => void): void };",
                    )
                }
                _ => None,
            }
        }
        Type::AliasRef {
            mangled,
            name: applied,
            ..
        } if applied == name => crate::runtime::prelude::utility_types::declaration_text(mangled),
        _ => None,
    }
}

/// TypeScript heritage accepts names with arguments. External declarations may
/// instead carry resolved object or intersection types, so give those a local
/// alias without changing their generic arguments or inherited member contract.
#[allow(clippy::too_many_arguments)]
fn render_ts_interface_parents(
    out: &mut String,
    name: &str,
    generics: &crate::GenericParameters,
    bases: &[Type],
    synthetic: Option<&str>,
    indent: &str,
    export_prefix: &str,
    occupied: &std::collections::BTreeSet<String>,
) -> String {
    let mut used = occupied.clone();
    used.extend(generics.names.iter().cloned());
    let mut parents = Vec::new();
    for (position, base) in bases.iter().enumerate() {
        if matches!(
            base,
            Type::InterfaceRef { .. } | Type::Alias { .. } | Type::AliasRef { .. }
        ) {
            parents.push(ts_type(base));
            continue;
        }
        let prefix = format!("__submilli_{name}_base{position}");
        let mut alias = prefix.clone();
        let mut suffix = 0usize;
        while !used.insert(alias.clone()) {
            suffix += 1;
            alias = format!("{prefix}_{suffix}");
        }
        let _ = writeln!(
            out,
            "{indent}{export_prefix}type {alias}{} = {};",
            ts_generics(generics),
            ts_type(base)
        );
        let args = if generics.is_empty() {
            String::new()
        } else {
            format!("<{}>", generics.names.join(", "))
        };
        parents.push(format!("{alias}{args}"));
    }
    if let Some(parent) = synthetic
        && !parents.iter().any(|base| base == parent)
    {
        parents.push(parent.to_string());
    }
    if parents.is_empty() {
        String::new()
    } else {
        format!(" extends {}", parents.join(", "))
    }
}

const ARRAY_FLAT_DECLARATION: &str =
    "flat<A, D extends number = 1>(this: A, depth?: D): FlatArray<A, D>[];";

/// `parent` is the rendered `extends` target, if it has one.
#[allow(clippy::too_many_arguments)]
fn render_ts_type(
    out: &mut String,
    name: &str,
    declared_name: &str,
    sym: &TypeSymbol,
    indent: &str,
    export_prefix: &str,
    parent: Option<&str>,
    occupied: &std::collections::BTreeSet<String>,
) {
    let kind = &sym.kind;
    let inner = format!("{indent}  ");
    // A type-only export of a class or enum declares the symbol unexported and
    // re-exports it with `export type { Name }`, so consumers get the type
    // without the value. Interfaces and aliases are already type-only, and
    // ambient globals / namespaces have no `export type` clause.
    let type_only_export =
        sym.type_only && export_prefix == "export " && is_value_bearing_type(kind);
    let decl_export_prefix = if type_only_export { "" } else { export_prefix };
    match kind {
        TypeKind::Interface {
            extends,
            generics,
            methods,
            call,
            construct,
            properties,
            index,
            more_indexes,
            ..
        } => {
            let parents = render_ts_interface_parents(
                out,
                name,
                generics,
                extends,
                parent,
                indent,
                export_prefix,
                occupied,
            );
            push_doc(out, type_doc(kind), indent);
            let _ = writeln!(
                out,
                "{indent}{export_prefix}interface {name}{}{} {{",
                ts_interface_generics(name, generics, export_prefix),
                parents
            );
            for index in crate::stored_index_signatures(index, more_indexes) {
                let ro = if index.readonly { "readonly " } else { "" };
                let _ = writeln!(
                    out,
                    "{inner}{ro}[key: {}]: {};",
                    ts_type(&index.key),
                    ts_type(&index.value)
                );
            }
            for (pname, prop) in properties {
                push_doc(out, &prop.doc, &inner);
                let ro = if prop.readonly { "readonly " } else { "" };
                let opt =
                    if prop.optional && methods.get(pname).is_none_or(|method| method.optional) {
                        "?"
                    } else {
                        ""
                    };
                let ty = methods.get(pname).map_or_else(
                    || ts_type(&prop.ty),
                    |method| ts_callable_property_type(method, &prop.ty),
                );
                let pname = member_name(pname);
                let _ = writeln!(out, "{inner}{ro}{pname}{opt}: {ty};");
            }
            for (prefix, m) in interface_signatures(call, construct) {
                push_doc(out, &m.doc, &inner);
                let ret = ts_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
                let _ = writeln!(
                    out,
                    "{inner}{}{}({}): {ret};",
                    prefix,
                    ts_generics(&m.generics),
                    ts_params_str(&m.params, m.doc.as_ref())
                );
            }
            for (mname, m) in methods {
                if properties.contains_key(mname) {
                    continue;
                }
                // The built-in's receiver type parameter and default are
                // bound by generic call inference; MethodSig cannot spell them.
                if export_prefix == "declare " && name == "Array" && mname == "flat" {
                    push_doc(out, &m.doc, &inner);
                    let _ = writeln!(out, "{inner}{ARRAY_FLAT_DECLARATION}");
                    continue;
                }
                for m in m.signatures() {
                    push_doc(out, &m.doc, &inner);
                    let ret =
                        ts_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
                    let optional = if m.optional { "?" } else { "" };
                    let mname = method_name(mname);
                    let _ = writeln!(
                        out,
                        "{inner}{mname}{optional}{}({}): {ret};",
                        ts_generics(&m.generics),
                        ts_params_str(&m.params, m.doc.as_ref())
                    );
                }
            }
            let _ = writeln!(out, "{indent}}}");
        }
        TypeKind::NumberEnum { variants, .. } => {
            let _ = writeln!(out, "{indent}{decl_export_prefix}enum {declared_name} {{");
            for (v, value) in variants {
                let _ = writeln!(out, "{inner}{v} = {value},");
            }
            let _ = writeln!(out, "{indent}}}");
        }
        TypeKind::StringEnum { variants, .. } => {
            let _ = writeln!(out, "{indent}{decl_export_prefix}enum {declared_name} {{");
            for (v, value) in variants {
                let _ = writeln!(out, "{inner}{v} = \"{}\",", escape_string_literal(value));
            }
            let _ = writeln!(out, "{indent}}}");
        }
        TypeKind::Alias { ty, .. }
            if let Some(text) = utility_declaration(name, ty, &sym.mangled_name) =>
        {
            let _ = writeln!(out, "{indent}{export_prefix}{text}");
        }
        TypeKind::Alias { generics, ty, .. } => {
            let _ = writeln!(
                out,
                "{indent}{export_prefix}type {name}{} = {};",
                ts_generics(generics),
                ts_type(ty)
            );
        }
        TypeKind::Class {
            generics,
            fields,
            methods,
            method_visibility,
            statics,
            static_visibility,
            static_fields,
            static_accessors,
            accessors,
            constructor,
            constructor_visibility,
            ..
        } => {
            // Private members are part of the in-memory class but never the public
            // API an agent can call, so they're omitted from the rendered surface
            // (`packages.docs` and the generated `.d.ts`). Privacy itself is enforced
            // by the typechecker; this only keeps private names/types out of the docs.
            let extends = parent.map(|parent| format!(" extends {parent}"));
            // TypeScript finds an inherited static up the `extends` chain, with
            // the visibility and optionality its own class gives it. Without an
            // `extends` clause, the class's own listing is all there is.
            let renders = |inherited_from: &Option<crate::MangledName>| {
                parent.is_none() || inherited_from.is_none()
            };
            let _ = writeln!(
                out,
                "{indent}{decl_export_prefix}{} {declared_name}{}{} {{",
                class_keyword(&sym.kind),
                ts_generics(generics),
                extends.unwrap_or_default()
            );
            // As TypeScript's own declaration emit, a class with private names
            // says so without naming them, which keeps it nominal for tsc.
            if sym.kind.has_private_names() {
                let _ = writeln!(out, "{inner}#private;");
            }
            for (fname, field) in static_fields
                .iter()
                .filter(|(_, field)| renders(&field.inherited_from))
            {
                let Some(modifier) = member_modifier(field.visibility, field.private_name) else {
                    continue;
                };
                push_doc(out, &field.doc, &inner);
                let ro = if field.readonly { "readonly " } else { "" };
                let fname = member_name(fname);
                let _ = writeln!(
                    out,
                    "{inner}{modifier}static {ro}{fname}: {};",
                    ts_type(&field.ty)
                );
            }
            render_class_static_accessors(
                out,
                static_accessors
                    .iter()
                    .filter(|accessor| renders(&accessor.inherited_from)),
                &inner,
                DocAudience::Author,
                ts_type,
            );
            for (mname, m) in statics.iter().filter(|(_, m)| renders(&m.inherited_from)) {
                let visibility = static_visibility.get(mname).copied().unwrap_or_default();
                let Some(modifier) = member_modifier(visibility, m.private_name) else {
                    continue;
                };
                for m in m.signatures() {
                    push_doc(out, &m.doc, &inner);
                    let ret =
                        ts_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
                    let mname = member_name(mname);
                    let _ = writeln!(
                        out,
                        "{inner}{modifier}static {mname}{}({}): {ret};",
                        ts_generics(&m.generics),
                        ts_params_str(&m.params, m.doc.as_ref())
                    );
                }
            }
            for (fname, field) in fields {
                let Some(modifier) = member_modifier(field.visibility, field.private_name) else {
                    continue;
                };
                if accessors.iter().any(|a| a.name() == fname) {
                    continue;
                }
                push_doc(out, &field.doc, &inner);
                let ro = if field.readonly { "readonly " } else { "" };
                let opt = if field.optional { "?" } else { "" };
                let fname = member_name(fname);
                let _ = writeln!(
                    out,
                    "{inner}{modifier}{ro}{fname}{opt}: {};",
                    ts_type(&field.ty)
                );
            }
            render_class_accessors(
                out,
                fields,
                accessors,
                &inner,
                DocAudience::Author,
                AccessorVisibility::AllExported,
                ts_type,
            );
            // A private constructor still renders, so a TypeScript consumer can't
            // call an implicit public one, but as `protected`: a subclass in the
            // class's own module is legal here, and tsc rejects `extends` of a
            // class whose constructor is `private`. Its parameters stay hidden. The
            // cost: tsc lets a consumer extend it, which Submilli rejects.
            let (modifier, params) = match constructor_visibility {
                crate::Visibility::Public => ("", constructor.as_slice()),
                crate::Visibility::Private => ("protected ", &[][..]),
                crate::Visibility::Protected => ("protected ", constructor.as_slice()),
            };
            let _ = writeln!(
                out,
                "{inner}{modifier}constructor({});",
                ts_params_str(params, None)
            );
            for (mname, m) in methods {
                let visibility = method_visibility.get(mname).copied().unwrap_or_default();
                let Some(modifier) = member_modifier(visibility, m.private_name) else {
                    continue;
                };
                for m in m.signatures() {
                    push_doc(out, &m.doc, &inner);
                    let ret =
                        ts_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
                    let optional = if m.optional { "?" } else { "" };
                    let mname = member_name(mname);
                    let _ = writeln!(
                        out,
                        "{inner}{modifier}{mname}{optional}{}({}): {ret};",
                        ts_generics(&m.generics),
                        ts_params_str(&m.params, m.doc.as_ref())
                    );
                }
            }
            let _ = writeln!(out, "{indent}}}");
        }
    }
    if type_only_export {
        if declared_name == name {
            let _ = writeln!(out, "{indent}export type {{ {name} }};");
        } else {
            let _ = writeln!(out, "{indent}export type {{ {declared_name} as {name} }};");
        }
    }
    out.push('\n');
}

/// The keywords that declare a class: `class` or `abstract class`.
fn class_keyword(kind: &TypeKind) -> &'static str {
    if kind.is_abstract_class() {
        "abstract class"
    } else {
        "class"
    }
}

pub(crate) fn is_value_bearing_type(kind: &TypeKind) -> bool {
    matches!(
        kind,
        TypeKind::Class { .. } | TypeKind::NumberEnum { .. } | TypeKind::StringEnum { .. }
    )
}

/// The modifier a class member renders with on the public surface, or `None`
/// for one it leaves out: a `private` member or a private name (`#x`).
fn member_modifier(visibility: crate::Visibility, private_name: bool) -> Option<&'static str> {
    if private_name {
        return None;
    }
    exported_member_modifier(visibility)
}

fn exported_member_modifier(visibility: crate::Visibility) -> Option<&'static str> {
    match visibility {
        crate::Visibility::Public => Some(""),
        crate::Visibility::Private => None,
        crate::Visibility::Protected => Some("protected "),
    }
}

/// Render a class's static accessors (`static get`/`static set`) for the
/// public surface (docs / `.d.ts`). Each half retains its `get`/`set` form,
/// matching `tsc --declaration` so subclass overrides check cleanly and each
/// half keeps its own documentation and visibility.
fn render_class_static_accessors<'a>(
    out: &mut String,
    static_accessors: impl IntoIterator<Item = &'a crate::StaticAccessorSig>,
    inner: &str,
    audience: DocAudience,
    fmt_ty: impl Fn(&Type) -> String,
) {
    use crate::AccessorSig;
    type GetterEntry<'a> = (&'static str, &'a Option<DocComment>, &'a Type);
    type SetterEntry<'a> = (&'static str, &'a Option<DocComment>, &'a Param);
    let mut by_name: BTreeMap<&'a str, (Option<GetterEntry<'a>>, Option<SetterEntry<'a>>)> =
        BTreeMap::new();
    for entry in static_accessors {
        let Some(modifier) = member_modifier(entry.visibility, entry.accessor.private_name())
        else {
            continue;
        };
        let slot = by_name.entry(entry.accessor.name()).or_insert((None, None));
        match &entry.accessor {
            AccessorSig::Getter { ret_ty, .. } => slot.0 = Some((modifier, &entry.doc, ret_ty)),
            AccessorSig::Setter { param, .. } => slot.1 = Some((modifier, &entry.doc, param)),
        }
    }
    for (name, (getter, setter)) in by_name {
        let name = member_name(name);
        if let Some((modifier, doc, ret_ty)) = getter {
            push_doc_for(out, doc, inner, audience);
            let _ = writeln!(
                out,
                "{inner}{modifier}static get {name}(): {};",
                fmt_ty(ret_ty)
            );
        }
        if let Some((modifier, doc, param)) = setter {
            push_doc_for(out, doc, inner, audience);
            let display_names = parameter_display_names(std::slice::from_ref(param), doc.as_ref());
            let raw_name = display_names
                .first()
                .map_or(param.name.as_str(), String::as_str);
            let param_name = if valid_parameter_name(raw_name) {
                raw_name
            } else {
                "value"
            };
            let _ = writeln!(
                out,
                "{inner}{modifier}static set {name}({param_name}: {});",
                fmt_ty(&param.ty)
            );
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccessorVisibility {
    AllExported,
    PublicOnly,
}

/// Render a class's accessor properties for the public surface (docs / `.d.ts`).
/// Public accessors can render as properties. Protected accessors retain their
/// `get` and `set` declarations so TypeScript checks overrides in subclasses.
fn render_class_accessors(
    out: &mut String,
    fields: &std::collections::BTreeMap<String, crate::FieldSig>,
    accessors: &[crate::AccessorSig],
    inner: &str,
    audience: DocAudience,
    visibility_filter: AccessorVisibility,
    fmt_ty: impl Fn(&Type) -> String,
) {
    use crate::AccessorSig;
    let mut by_name: std::collections::BTreeMap<&str, (Option<&Type>, Option<&crate::Param>)> =
        std::collections::BTreeMap::new();
    for acc in accessors.iter().filter(|acc| !acc.private_name()) {
        let entry = by_name.entry(acc.name()).or_insert((None, None));
        match acc {
            AccessorSig::Getter { ret_ty, .. } => entry.0 = Some(ret_ty),
            AccessorSig::Setter { param, .. } => entry.1 = Some(param),
        }
    }
    for (name, (get, set)) in by_name {
        let visibility = fields
            .get(name)
            .map_or_else(Default::default, |field| field.visibility);
        if visibility_filter == AccessorVisibility::PublicOnly && !visibility.is_public() {
            continue;
        }
        let Some(modifier) = exported_member_modifier(visibility) else {
            continue;
        };
        // The property's documentation is its field's.
        if let Some(field) = fields.get(name) {
            push_doc_for(out, &field.doc, inner, audience);
        }
        let name = member_name(name);
        match (get, set) {
            (Some(r), Some(p)) if visibility.is_public() && r == &p.ty => {
                let _ = writeln!(out, "{inner}{name}: {};", fmt_ty(r));
            }
            (Some(r), None) if visibility.is_public() => {
                let _ = writeln!(out, "{inner}readonly {name}: {};", fmt_ty(r));
            }
            (get, set) => {
                if let Some(r) = get {
                    let _ = writeln!(out, "{inner}{modifier}get {name}(): {};", fmt_ty(r));
                }
                if let Some(p) = set {
                    let _ = writeln!(
                        out,
                        "{inner}{modifier}set {name}({}: {});",
                        p.name,
                        fmt_ty(&p.ty)
                    );
                }
            }
        }
    }
}

fn render_ts_type_with_ctor(
    out: &mut String,
    values: &BTreeMap<String, crate::ValueSymbol>,
    types: &BTreeMap<String, TypeSymbol>,
    name: &str,
    indent: &str,
    export_prefix: &str,
    parent: Option<&str>,
) {
    let ctor = format!("{name}Constructor");
    let ctor_sym = types.get(&ctor);
    let synthesize_binding = !values.contains_key(name);
    if let Some(sym) = types.get(name) {
        if !matches!(sym.kind, TypeKind::Interface { .. }) {
            push_doc(out, type_doc(&sym.kind), indent);
        }
        let render_as_interface = matches!(sym.kind, TypeKind::Class { .. })
            && ctor_sym.is_some_and(|ctor| {
                synthesize_binding || value_typed_by_constructor(values, name, ctor)
            });
        if render_as_interface {
            render_class_as_interface(out, name, sym, indent, export_prefix, parent);
        } else {
            render_ts_type(
                out,
                name,
                name,
                sym,
                indent,
                export_prefix,
                parent,
                &types.keys().cloned().collect(),
            );
        }
    }
    if let Some(sym) = ctor_sym {
        if !matches!(sym.kind, TypeKind::Interface { .. }) {
            push_doc(out, type_doc(&sym.kind), indent);
        }
        render_ts_type(
            out,
            &ctor,
            &ctor,
            sym,
            indent,
            export_prefix,
            None,
            &types.keys().cloned().collect(),
        );
        if synthesize_binding {
            let _ = writeln!(out, "{indent}{export_prefix}const {name}: {ctor};\n");
        }
    }
}

fn render_ts_namespace(
    out: &mut String,
    name: &str,
    ns: &NamespaceSymbol,
    indent: &str,
    export_prefix: &str,
) {
    push_doc(out, &ns.doc, indent);
    let _ = writeln!(out, "{indent}{export_prefix}namespace {name} {{");
    let inner = format!("{indent}  ");
    for (vname, sym) in &ns.values {
        push_doc(out, value_doc(&sym.kind), &inner);
        render_ts_value(out, vname, None, sym, &inner, "");
    }
    let occupied: std::collections::BTreeSet<_> = ns
        .types
        .keys()
        .cloned()
        .chain(
            collect_type_references(&[serde_json::to_value(ns)])
                .into_iter()
                .map(|reference| reference.name),
        )
        .collect();
    for (tname, sym) in &ns.types {
        if !matches!(sym.kind, TypeKind::Interface { .. }) {
            push_doc(out, type_doc(&sym.kind), &inner);
        }
        if class_paired_with_constructor_value(&ns.values, &ns.types, tname, sym) {
            render_class_as_interface(out, tname, sym, &inner, "", None);
        } else {
            render_ts_type(out, tname, tname, sym, &inner, "", None, &occupied);
        }
    }
    for (nname, sub) in &ns.namespaces {
        render_ts_namespace(out, nname, sub, &inner, "");
    }
    let _ = writeln!(out, "{indent}}}\n");
}

/// Render a `TypeKind::Class` as a TypeScript `interface` with only its public
/// instance members (no constructors, statics, or non-public members).
fn render_class_as_interface(
    out: &mut String,
    name: &str,
    sym: &TypeSymbol,
    indent: &str,
    export_prefix: &str,
    parent: Option<&str>,
) {
    let TypeKind::Class {
        generics,
        fields,
        methods,
        method_visibility,
        accessors,
        ..
    } = &sym.kind
    else {
        return;
    };
    let inner = format!("{indent}  ");
    let extends = parent.map(|parent| format!(" extends {parent}"));
    let _ = writeln!(
        out,
        "{indent}{export_prefix}interface {name}{}{} {{",
        ts_generics(generics),
        extends.unwrap_or_default()
    );
    for (fname, field) in fields {
        if !field.visibility.is_public() || field.private_name {
            continue;
        }
        if accessors.iter().any(|a| a.name() == fname) {
            continue;
        }
        push_doc(out, &field.doc, &inner);
        let ro = if field.readonly { "readonly " } else { "" };
        let opt = if field.optional { "?" } else { "" };
        let fname = member_name(fname);
        let _ = writeln!(out, "{inner}{ro}{fname}{opt}: {};", ts_type(&field.ty));
    }
    render_class_accessors(
        out,
        fields,
        accessors,
        &inner,
        DocAudience::Author,
        AccessorVisibility::PublicOnly,
        ts_type,
    );
    for (mname, m) in methods {
        let visibility = method_visibility.get(mname).copied().unwrap_or_default();
        if !visibility.is_public() || m.private_name {
            continue;
        }
        for m in m.signatures() {
            push_doc(out, &m.doc, &inner);
            let ret = ts_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
            let optional = if m.optional { "?" } else { "" };
            let mname = method_name(mname);
            let _ = writeln!(
                out,
                "{inner}{mname}{optional}{}({}): {ret};",
                ts_generics(&m.generics),
                ts_params_str(&m.params, m.doc.as_ref())
            );
        }
    }
    let _ = writeln!(out, "{indent}}}\n");
}

/// Whether `sym` is a class paired with a value of the same name typed by its
/// `{name}Constructor` interface. In TypeScript, declaring both `const X` and
/// `class X` is a duplicate identifier; rendering the class as an `interface`
/// keeps its public instance type alongside the constructor binding.
fn class_paired_with_constructor_value(
    values: &BTreeMap<String, crate::ValueSymbol>,
    types: &BTreeMap<String, TypeSymbol>,
    name: &str,
    sym: &TypeSymbol,
) -> bool {
    matches!(sym.kind, TypeKind::Class { .. })
        && types
            .get(&format!("{name}Constructor"))
            .is_some_and(|ctor| value_typed_by_constructor(values, name, ctor))
}

/// Whether `values[name]` is a `const`/`let` binding typed by `ctor`'s
/// constructor interface (e.g. `const RegExp: RegExpConstructor`).
fn value_typed_by_constructor(
    values: &BTreeMap<String, crate::ValueSymbol>,
    name: &str,
    ctor: &TypeSymbol,
) -> bool {
    matches!(ctor.kind, TypeKind::Interface { .. })
        && values.get(name).is_some_and(|value| {
            let ty = match &value.kind {
                ValueKind::Const { ty, .. } | ValueKind::Let { ty, .. } => ty,
                ValueKind::Function { .. } => return false,
            };
            matches!(
                ty.peel(),
                Type::InterfaceRef { mangled, .. } if mangled == &ctor.mangled_name
            )
        })
}

fn ts_callable_property_type(method: &crate::MethodSig, value: &Type) -> String {
    let signatures = method
        .signatures()
        .map(|signature| {
            format!(
                "{}({}): {};",
                ts_generics(&signature.generics),
                ts_params_str(&signature.params, signature.doc.as_ref()),
                ts_return_type(
                    &signature.params,
                    &signature.ret,
                    signature.predicate.as_ref(),
                    signature.doc.as_ref()
                )
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{{ {signatures} }} & {}",
        intersection_member(value, ts_type)
    )
}

fn intersection_member(ty: &Type, format_type: impl FnOnce(&Type) -> String) -> String {
    let rendered = format_type(ty);
    if matches!(
        ty,
        Type::Function { .. } | Type::Union(_) | Type::Conditional { .. }
    ) {
        format!("({rendered})")
    } else {
        rendered
    }
}

fn ts_params_str(params: &[Param], doc: Option<&DocComment>) -> String {
    rendered_params(params, doc, ts_type)
}

fn ts_return_type(
    params: &[Param],
    ret: &Type,
    predicate: Option<&TypePredicate>,
    doc: Option<&DocComment>,
) -> String {
    predicate
        .and_then(|predicate| render_type_predicate(params, predicate, doc, ts_type))
        .unwrap_or_else(|| ts_type(ret))
}

fn doc_return_type(
    params: &[Param],
    ret: &Type,
    predicate: Option<&TypePredicate>,
    doc: Option<&DocComment>,
) -> String {
    predicate
        .and_then(|predicate| render_type_predicate(params, predicate, doc, ToString::to_string))
        .unwrap_or_else(|| ret.to_string())
}

fn render_type_predicate(
    params: &[Param],
    predicate: &TypePredicate,
    doc: Option<&DocComment>,
    format_type: impl Fn(&Type) -> String,
) -> Option<String> {
    if predicate.subject.is_this() {
        return Some(ts_predicate(predicate, "this", || {
            format_type(&predicate.asserted_type)
        }));
    }
    let index = predicate.parameter_index as usize;
    let param = params.get(index)?;
    let names = parameter_display_names(params, doc);
    let name = names.get(index)?;
    let generic_param = matches!(param.ty, Type::TypeVar(_) | Type::GenericParam { .. });
    Some(ts_predicate(predicate, name, || {
        if generic_param {
            format!(
                "{} & {}",
                format_type(&param.ty),
                intersection_member(&predicate.asserted_type, format_type)
            )
        } else {
            format_type(&predicate.asserted_type)
        }
    }))
}

/// `x is T`, `asserts x is T` or `asserts x`.
fn ts_predicate(
    predicate: &TypePredicate,
    name: &str,
    asserted: impl FnOnce() -> String,
) -> String {
    match predicate.kind {
        crate::PredicateKind::Guard => format!("{name} is {}", asserted()),
        crate::PredicateKind::Asserts => format!("asserts {name} is {}", asserted()),
        crate::PredicateKind::AssertsTruthy => format!("asserts {name}"),
    }
}

fn ts_type(ty: &Type) -> String {
    match ty {
        Type::Refined { original, ty } => format!("({} & {})", ts_type(original), ts_type(ty)),
        Type::Number => "number".to_string(),
        Type::NumberLiteral(n) => n.0.to_string(),
        Type::BigInt => "bigint".to_string(),
        Type::BigIntLiteral(digits) => format!("{digits}n"),
        Type::String => "string".to_string(),
        Type::TemplateLiteral { .. } => ty.to_string(),
        Type::StringLiteral(s) => format!("\"{}\"", escape_string_literal(s)),
        Type::Uint8Array => "Uint8Array".to_string(),
        Type::Boolean => "boolean".to_string(),
        Type::BooleanLiteral(value) => value.to_string(),
        Type::Null => "null".to_string(),
        Type::Undefined => "undefined".to_string(),
        Type::Void => "void".to_string(),
        Type::Unknown => "unknown".to_string(),
        Type::NonPrimitive => "object".to_string(),
        Type::Function {
            generics,
            params,
            ret,
            predicate,
            has_rest,
            optional,
        } => {
            let params = params
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let prefix = if *has_rest && i == params.len().saturating_sub(1) {
                        "..."
                    } else {
                        ""
                    };
                    let fixed = params.len().saturating_sub(usize::from(*has_rest));
                    if i < fixed && i >= fixed.saturating_sub(*optional) {
                        let shown = crate::types::shown_beside_optional_marker(p);
                        format!("{prefix}arg{i}?: {}", ts_type(&shown))
                    } else {
                        format!("{prefix}arg{i}: {}", ts_type(p))
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            let ret = predicate.as_deref().map_or_else(
                || ts_type(ret),
                |p| {
                    let name = if p.subject.is_this() {
                        "this".to_string()
                    } else {
                        format!("arg{}", p.parameter_index)
                    };
                    ts_predicate(p, &name, || ts_type(&p.asserted_type))
                },
            );
            format!("{}({params}) => {ret}", ts_generics(generics))
        }
        Type::Object {
            fields,
            index,
            more_indexes,
        } => {
            let mut members: Vec<String> = fields
                .iter()
                .map(|(name, field)| {
                    let opt = if field.optional { "?" } else { "" };
                    let ro = if field.readonly { "readonly " } else { "" };
                    let name = member_name(name);
                    format!("{ro}{name}{opt}: {}", ts_type(&field.ty))
                })
                .collect();
            for index in crate::stored_index_signatures(index, more_indexes) {
                let ro = if index.readonly { "readonly " } else { "" };
                members.push(format!(
                    "{ro}[key: {}]: {}",
                    ts_type(&index.key),
                    ts_type(&index.value)
                ));
            }
            if members.is_empty() {
                "{}".into()
            } else {
                format!("{{ {} }}", members.join("; "))
            }
        }
        Type::Array(elem) => format!("{}[]", ts_type_array_element(elem)),
        Type::Tuple(tuple) => {
            let prefix_len = tuple.fixed_prefix_len();
            let mut rendered = Vec::with_capacity(
                tuple
                    .elements
                    .len()
                    .saturating_add(usize::from(tuple.variadic.is_some())),
            );
            for (index, ty) in tuple.elements[..prefix_len].iter().enumerate() {
                if tuple.is_optional_prefix(index) {
                    rendered.push(format!("({})?", ts_type(ty)));
                } else {
                    rendered.push(ts_type(ty));
                }
            }
            if let Some(variadic) = &tuple.variadic {
                rendered.push(format!("...{}", ts_type(&variadic.ty)));
            }
            for ty in &tuple.elements[prefix_len..] {
                rendered.push(ts_type(ty));
            }
            format!("[{}]", rendered.join(", "))
        }
        Type::Readonly(inner) if is_named_readonly_collection(inner) => {
            format!("Readonly{}", ts_type(inner))
        }
        Type::Readonly(inner) if matches!(inner.as_ref(), Type::Array(_) | Type::Tuple(_)) => {
            format!("readonly {}", ts_type(inner))
        }
        Type::Readonly(inner) => format!("Readonly<{}>", ts_type(inner)),
        Type::Error => "never".to_string(),
        Type::Never => "never".to_string(),
        Type::TypeVar(name) | Type::GenericParam { name, .. } => name.clone(),
        Type::KeyOf(_)
        | Type::IndexedAccess { .. }
        | Type::Mapped { .. }
        | Type::Conditional { .. } => ty.to_string(),
        Type::Intersection(members) => members
            .iter()
            .map(|member| intersection_member(member, ts_type))
            .collect::<Vec<_>>()
            .join(" & "),
        Type::InterfaceRef { name, args, .. }
        | Type::ClassRef { name, args, .. }
        | Type::Alias { name, args, .. } => ts_named_type(name, args),
        Type::NumberEnum { name, .. } | Type::StringEnum { name, .. } => {
            match ty.enum_member_name() {
                Some((_, member, _)) => format!("{name}.{member}"),
                None => name.clone(),
            }
        }
        Type::Union(members) => crate::types::union_display_order(members)
            .into_iter()
            .map(ts_type_union_member)
            .collect::<Vec<_>>()
            .join(" | "),
        Type::AliasRef { name, args, .. } => ts_named_type(name, args),
    }
}

fn ts_named_type(name: &str, args: &[Type]) -> String {
    if args.is_empty() {
        return name.to_string();
    }
    let args = args.iter().map(ts_type).collect::<Vec<_>>().join(", ");
    format!("{name}<{args}>")
}

fn is_named_readonly_collection(inner: &Type) -> bool {
    match inner {
        Type::InterfaceRef { mangled, name, .. } | Type::ClassRef { mangled, name, .. } => {
            matches!(name.as_str(), "Map" | "Set" | "Array")
                && mangled == &crate::mangle::prelude(name)
        }
        _ => false,
    }
}

fn ts_type_array_element(ty: &Type) -> String {
    match ty {
        Type::Readonly(inner) if matches!(inner.as_ref(), Type::Array(_) | Type::Tuple(_)) => {
            format!("({})", ts_type(ty))
        }
        Type::Function { .. }
        | Type::Union(_)
        | Type::KeyOf(_)
        | Type::Conditional { .. }
        | Type::Intersection(_) => {
            format!("({})", ts_type(ty))
        }
        _ => ts_type(ty),
    }
}

fn ts_type_union_member(ty: &Type) -> String {
    match ty {
        Type::Function { .. } | Type::Conditional { .. } => format!("({})", ts_type(ty)),
        _ => ts_type(ty),
    }
}

/// ECMAScript hard reserved words, forbidden as identifier bindings and
/// `class`/`enum` declaration names alike.
fn is_js_reserved_word(name: &str) -> bool {
    matches!(
        name,
        "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "new"
            | "null"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
    )
}

fn is_ts_reserved_word(name: &str) -> bool {
    is_js_reserved_word(name)
        || matches!(
            name,
            "as" | "async"
                | "await"
                | "from"
                | "get"
                | "let"
                | "of"
                | "set"
                | "static"
                | "using"
                | "yield"
        )
}

/// Names TypeScript forbids on a `class` or `enum` declaration (`TS1005`/
/// `TS1359` for reserved words; `TS2414`/`TS2431` for built-in type keywords)
/// or in same-module type references and `extends` clauses (`infer`, `keyof`,
/// `readonly`, `unique`, `implements`, `await`). Contextual keywords such as
/// `get`, `from`, `as`, `let`, and `async` stay unrenamed.
fn is_disallowed_type_decl_name(name: &str) -> bool {
    is_js_reserved_word(name)
        || matches!(
            name,
            "any"
                | "unknown"
                | "never"
                | "number"
                | "string"
                | "boolean"
                | "bigint"
                | "symbol"
                | "object"
                | "undefined"
                | "infer"
                | "keyof"
                | "readonly"
                | "unique"
                | "implements"
                | "await"
        )
}

fn render_value_with_doc(
    out: &mut String,
    name: &str,
    kind: &ValueKind,
    indent: &str,
    audience: DocAudience,
) {
    match kind {
        ValueKind::Function { .. } => {
            let doc = value_doc(kind);
            for sig in kind.function_signatures().unwrap_or_default() {
                push_doc_for(out, doc, indent, audience);
                let ret =
                    doc_return_type(&sig.params, &sig.ret, sig.predicate.as_ref(), doc.as_ref());
                let _ = writeln!(
                    out,
                    "{indent}function {name}{}({}): {ret};\n",
                    generics_str(&sig.generics),
                    params_str(&sig.params, doc.as_ref())
                );
            }
        }
        ValueKind::Let { ty, .. } => {
            push_doc_for(out, value_doc(kind), indent, audience);
            let _ = writeln!(out, "{indent}let {name}: {ty};\n");
        }
        ValueKind::Const { ty, .. } => {
            push_doc_for(out, value_doc(kind), indent, audience);
            let _ = writeln!(out, "{indent}const {name}: {ty};\n");
        }
    }
}

fn render_type(out: &mut String, name: &str, sym: &TypeSymbol, indent: &str) {
    render_type_for(out, name, sym, indent, DocAudience::Author, false);
}

fn render_type_for(
    out: &mut String,
    name: &str,
    sym: &TypeSymbol,
    indent: &str,
    audience: DocAudience,
    allow_type_only_export: bool,
) {
    let inner = format!("{indent}  ");
    let type_only_export =
        allow_type_only_export && sym.type_only && is_value_bearing_type(&sym.kind);
    match &sym.kind {
        TypeKind::Interface {
            extends,
            generics,
            methods,
            call,
            construct,
            properties,
            ..
        } => {
            let parent = interface_parents(extends, None, ToString::to_string);
            let _ = writeln!(
                out,
                "{indent}interface {name}{}{parent} {{",
                generics_str(generics)
            );
            for (pname, prop) in properties {
                push_doc_for(out, &prop.doc, &inner, audience);
                let ro = if prop.readonly { "readonly " } else { "" };
                let opt =
                    if prop.optional && methods.get(pname).is_none_or(|method| method.optional) {
                        "?"
                    } else {
                        ""
                    };
                let ty = methods.get(pname).map_or_else(
                    || prop.ty.to_string(),
                    |method| ts_callable_property_type(method, &prop.ty),
                );
                let pname = member_name(pname);
                let _ = writeln!(out, "{inner}{ro}{pname}{opt}: {ty};");
            }
            for (prefix, m) in interface_signatures(call, construct) {
                push_doc_for(out, &m.doc, &inner, audience);
                let ret = doc_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
                let _ = writeln!(
                    out,
                    "{inner}{}{}({}): {ret};",
                    prefix,
                    generics_str(&m.generics),
                    params_str(&m.params, m.doc.as_ref()),
                );
            }
            for (mname, m) in methods {
                if properties.contains_key(mname) {
                    continue;
                }
                if sym.mangled_name == crate::mangle::prelude("Array") && mname == "flat" {
                    push_doc_for(out, &m.doc, &inner, audience);
                    let _ = writeln!(out, "{inner}{ARRAY_FLAT_DECLARATION}");
                    continue;
                }
                for m in m.signatures() {
                    push_doc_for(out, &m.doc, &inner, audience);
                    let mname = method_name(mname);
                    let ret =
                        doc_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
                    let _ = writeln!(
                        out,
                        "{inner}{mname}{}{}({}): {ret};",
                        if m.optional { "?" } else { "" },
                        generics_str(&m.generics),
                        params_str(&m.params, m.doc.as_ref()),
                    );
                }
            }
            let _ = writeln!(out, "{indent}}}");
        }
        TypeKind::NumberEnum { variants, .. } => {
            let _ = writeln!(out, "{indent}enum {name} {{");
            for (v, value) in variants {
                let _ = writeln!(out, "{inner}{v} = {value},");
            }
            let _ = writeln!(out, "{indent}}}");
        }
        TypeKind::StringEnum { variants, .. } => {
            let _ = writeln!(out, "{indent}enum {name} {{");
            for (v, value) in variants {
                let _ = writeln!(out, "{inner}{v} = \"{}\",", escape_string_literal(value));
            }
            let _ = writeln!(out, "{indent}}}");
        }
        TypeKind::Alias { ty, .. }
            if let Some(text) = utility_declaration(name, ty, &sym.mangled_name) =>
        {
            let _ = writeln!(out, "{indent}{text}");
        }
        TypeKind::Alias { generics, ty, .. } => {
            let _ = writeln!(out, "{indent}type {name}{} = {ty};", generics_str(generics));
        }
        TypeKind::Class {
            generics,
            fields,
            methods,
            method_visibility,
            statics,
            static_visibility,
            static_fields,
            static_accessors,
            accessors,
            constructor,
            constructor_visibility,
            ..
        } => {
            // Private members exist in the class but are never callable from a
            // consumer, so they're omitted from the rendered API surface
            // (`packages.docs`). Privacy is enforced by the typechecker; this only
            // keeps private names/types out of the agent-facing docs.
            let _ = writeln!(
                out,
                "{indent}{} {name}{} {{",
                class_keyword(&sym.kind),
                generics_str(generics)
            );
            for (fname, field) in static_fields {
                let Some(modifier) = member_modifier(field.visibility, field.private_name) else {
                    continue;
                };
                push_doc_for(out, &field.doc, &inner, audience);
                let ro = if field.readonly { "readonly " } else { "" };
                let fname = member_name(fname);
                let _ = writeln!(out, "{inner}{modifier}static {ro}{fname}: {};", field.ty);
            }
            render_class_static_accessors(
                out,
                static_accessors,
                &inner,
                audience,
                ToString::to_string,
            );
            for (mname, m) in statics {
                let visibility = static_visibility.get(mname).copied().unwrap_or_default();
                let Some(modifier) = member_modifier(visibility, m.private_name) else {
                    continue;
                };
                for m in m.signatures() {
                    push_doc_for(out, &m.doc, &inner, audience);
                    let mname = member_name(mname);
                    let ret =
                        doc_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
                    let _ = writeln!(
                        out,
                        "{inner}{modifier}static {mname}{}({}): {ret};",
                        generics_str(&m.generics),
                        params_str(&m.params, m.doc.as_ref()),
                    );
                }
            }
            for (fname, field) in fields {
                let Some(modifier) = member_modifier(field.visibility, field.private_name) else {
                    continue;
                };
                if accessors.iter().any(|a| a.name() == fname) {
                    continue;
                }
                push_doc_for(out, &field.doc, &inner, audience);
                let ro = if field.readonly { "readonly " } else { "" };
                let opt = if field.optional { "?" } else { "" };
                let fname = member_name(fname);
                let _ = writeln!(out, "{inner}{modifier}{ro}{fname}{opt}: {};", field.ty);
            }
            render_class_accessors(
                out,
                fields,
                accessors,
                &inner,
                audience,
                AccessorVisibility::AllExported,
                ToString::to_string,
            );
            if let Some(modifier) = exported_member_modifier(*constructor_visibility) {
                let _ = writeln!(
                    out,
                    "{inner}{modifier}constructor({});",
                    params_str(constructor, None)
                );
            }
            for (mname, m) in methods {
                let visibility = method_visibility.get(mname).copied().unwrap_or_default();
                let Some(modifier) = member_modifier(visibility, m.private_name) else {
                    continue;
                };
                for m in m.signatures() {
                    push_doc_for(out, &m.doc, &inner, audience);
                    let mname = member_name(mname);
                    let ret =
                        doc_return_type(&m.params, &m.ret, m.predicate.as_ref(), m.doc.as_ref());
                    let _ = writeln!(
                        out,
                        "{inner}{modifier}{mname}{}{}({}): {ret};",
                        if m.optional { "?" } else { "" },
                        generics_str(&m.generics),
                        params_str(&m.params, m.doc.as_ref()),
                    );
                }
            }
            let _ = writeln!(out, "{indent}}}");
        }
    }
    if type_only_export {
        let _ = writeln!(out, "{indent}export type {{ {name} }};");
    }
    out.push('\n');
}

/// Render `name`'s interface followed by its `{name}Constructor` (the `new` /
/// static side, e.g. `Array.isArray`) and the `const name: nameConstructor`
/// binding that ties them — the lib.d.ts shape an LLM expects. Either half may
/// be absent.
fn render_type_with_ctor(
    out: &mut String,
    types: &BTreeMap<String, TypeSymbol>,
    name: &str,
    indent: &str,
) {
    if let Some(sym) = types.get(name) {
        push_doc(out, type_doc(&sym.kind), indent);
        render_type(out, name, sym, indent);
    }
    let ctor = format!("{name}Constructor");
    if let Some(sym) = types.get(&ctor) {
        push_doc(out, type_doc(&sym.kind), indent);
        render_type(out, &ctor, sym, indent);
        let _ = writeln!(out, "{indent}const {name}: {ctor};\n");
    }
}

fn render_namespace(out: &mut String, name: &str, ns: &NamespaceSymbol, indent: &str) {
    let _ = writeln!(out, "{indent}namespace {name} {{");
    let inner = format!("{indent}  ");
    for (vname, sym) in &ns.values {
        render_value_with_doc(out, vname, &sym.kind, &inner, DocAudience::Author);
    }
    for (tname, sym) in &ns.types {
        // The namespace's own values already bind each `XConstructor` to `X`,
        // so render every type (constructors included) plainly — no merge.
        push_doc(out, type_doc(&sym.kind), &inner);
        render_type(out, tname, sym, &inner);
    }
    for (nname, sub) in &ns.namespaces {
        render_namespace(out, nname, sub, &inner);
    }
    let _ = writeln!(out, "{indent}}}\n");
}

fn ts_generics(generics: &crate::GenericParameters) -> String {
    format_generics(generics, ts_type)
}

fn generics_str(generics: &crate::GenericParameters) -> String {
    format_generics(generics, Type::to_string)
}

fn format_generics(
    generics: &crate::GenericParameters,
    format_type: impl Fn(&Type) -> String,
) -> String {
    if generics.is_empty() {
        String::new()
    } else {
        format!(
            "<{}>",
            generics
                .iter()
                .map(|name| {
                    let mut out = name.clone();
                    if let Some(constraint) = generics.constraints.get(name) {
                        out.push_str(" extends ");
                        out.push_str(&format_type(constraint));
                    }
                    if let Some(default) = generics.defaults.get(name) {
                        out.push_str(" = ");
                        out.push_str(&format_type(default));
                    }
                    out
                })
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

// TS ≥5.6 hard-codes that the global `Iterable`/`Iterator` types take three
// type parameters; phantom defaults satisfy the checker while keeping
// single-argument usage (`Iterable<T>`) valid.
fn ts_interface_generics(
    name: &str,
    generics: &crate::GenericParameters,
    export_prefix: &str,
) -> String {
    if export_prefix == "declare "
        && matches!(name, "Iterable" | "Iterator")
        && let [t] = generics.names.as_slice()
    {
        return format!("<{t}, TReturn = any, TNext = any>");
    }
    ts_generics(generics)
}

fn params_str(params: &[Param], doc: Option<&DocComment>) -> String {
    rendered_params(params, doc, ToString::to_string)
}

fn rendered_params(
    params: &[Param],
    doc: Option<&DocComment>,
    format_type: impl Fn(&Type) -> String,
) -> String {
    let names = parameter_display_names(params, doc);
    params
        .iter()
        .zip(names)
        .enumerate()
        .map(|(index, (p, name))| {
            let prefix = if p.rest { "..." } else { "" };
            // A parameter a required one follows can't be written `x?`.
            let later_required = params
                .iter()
                .skip(index.saturating_add(1))
                .any(|later| !later.is_omittable() && !later.rest);
            let opt = if p.is_omittable() && !later_required {
                "?"
            } else {
                ""
            };
            // `x?: T` already admits `undefined`; printing it again is noise.
            let ty = if opt.is_empty() {
                p.ty.clone()
            } else {
                crate::types::shown_beside_optional_marker(&p.ty)
            };
            format!("{prefix}{name}{opt}: {}", format_type(&ty))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Binding patterns are lowered to compiler-only names. Documentation uses a
/// positional JSDoc name when valid, or a unique positional placeholder.
fn parameter_display_names(params: &[Param], doc: Option<&DocComment>) -> Vec<String> {
    let tags: Vec<_> = doc
        .into_iter()
        .flat_map(|doc| &doc.params)
        .filter(|tag| !tag.name.contains('.'))
        .collect();
    let mut used: BTreeSet<String> = params
        .iter()
        .filter(|p| !crate::lower_patterns::is_pattern_param(&p.name))
        .map(|p| p.name.clone())
        .collect();
    params
        .iter()
        .enumerate()
        .map(|(index, param)| {
            if !crate::lower_patterns::is_pattern_param(&param.name) {
                return param.name.clone();
            }
            if let Some(tag) = tags.get(index)
                && valid_parameter_name(&tag.name)
                && used.insert(tag.name.clone())
            {
                return tag.name.clone();
            }
            let mut name = format!("arg{index}");
            while !used.insert(name.clone()) {
                name.push('_');
            }
            name
        })
        .collect()
}

fn valid_parameter_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '_' | '$'))
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '$'))
        && !is_ts_reserved_word(name)
        && !matches!(
            name,
            "arguments"
                | "eval"
                | "implements"
                | "interface"
                | "package"
                | "private"
                | "protected"
                | "public"
        )
}

fn push_doc(out: &mut String, doc: &Option<DocComment>, indent: &str) {
    push_doc_for(out, doc, indent, DocAudience::Author);
}

fn push_doc_for(out: &mut String, doc: &Option<DocComment>, indent: &str, audience: DocAudience) {
    let Some(doc) = doc else { return };
    let mut lines: Vec<String> = doc.summary.lines().map(str::to_string).collect();
    for p in &doc.params {
        lines.push(format!("@param {} {}", p.name, p.description));
    }
    let capabilities = match audience {
        DocAudience::Author => doc.capabilities.as_slice(),
        DocAudience::Agent => &[],
    };
    for cap in capabilities {
        let mut line = format!("@capability {}", cap.capability);
        if !cap.bindings.is_empty() {
            let bindings = cap
                .bindings
                .iter()
                .map(|b| {
                    let value = match &b.kind {
                        DocCapabilityBindingKind::Parameter { param, path, .. }
                            if *param == b.field && path.is_empty() =>
                        {
                            String::new()
                        }
                        DocCapabilityBindingKind::Parameter { param, path, .. } => {
                            let suffix = path
                                .iter()
                                .map(|part| format!(".{part}"))
                                .collect::<String>();
                            format!(": ${param}{suffix}")
                        }
                        DocCapabilityBindingKind::Type { name, .. } => format!(": {name}"),
                        DocCapabilityBindingKind::Literal { value, .. } => {
                            format!(": {}", literal_str(value))
                        }
                    };
                    format!("{}{}", b.field, value)
                })
                .collect::<Vec<_>>()
                .join(", ");
            line.push_str(&format!(" {{ {bindings} }}"));
        }
        if !cap.description.is_empty() {
            line.push_str(" - ");
            line.push_str(&cap.description);
        }
        lines.push(line);
    }
    if let Some(r) = &doc.returns {
        lines.push(format!("@returns {}", r.description));
    }
    if lines.is_empty() {
        return;
    }
    let _ = writeln!(out, "{indent}/**");
    for line in lines {
        let _ = writeln!(out, "{indent} * {line}");
    }
    let _ = writeln!(out, "{indent} */");
}

fn literal_str(value: &DocCapabilityLiteral) -> String {
    match value {
        DocCapabilityLiteral::String(s) => {
            format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
        }
        DocCapabilityLiteral::Number(n) => n.clone(),
        DocCapabilityLiteral::Boolean(v) => v.to_string(),
        DocCapabilityLiteral::Null => "null".to_string(),
    }
}

fn value_doc(kind: &ValueKind) -> &Option<DocComment> {
    match kind {
        ValueKind::Function { doc, .. }
        | ValueKind::Let { doc, .. }
        | ValueKind::Const { doc, .. } => doc,
    }
}

fn type_doc(kind: &TypeKind) -> &Option<DocComment> {
    match kind {
        TypeKind::Interface { doc, .. }
        | TypeKind::Class { doc, .. }
        | TypeKind::NumberEnum { doc, .. }
        | TypeKind::StringEnum { doc, .. }
        | TypeKind::Alias { doc, .. } => doc,
    }
}

/// A method name as declaration source. `new(…)` would declare a construct
/// signature, so a method named `new` is quoted, as any non-identifier is.
pub(crate) fn method_name(name: &str) -> Cow<'_, str> {
    if name == "new" {
        return Cow::Borrowed("\"new\"");
    }
    member_name(name)
}

/// An interface's call signatures, then its construct signatures, each with
/// what its declaration line starts with.
fn interface_signatures<'a>(
    call: &'a Option<crate::MethodSig>,
    construct: &'a Option<crate::MethodSig>,
) -> impl Iterator<Item = (&'static str, crate::MethodSig)> + 'a {
    [("", call), ("new ", construct)]
        .into_iter()
        .flat_map(|(prefix, sig)| {
            sig.iter()
                .flat_map(move |sig| sig.signatures().map(move |sig| (prefix, sig)))
        })
}

/// A member name as declaration source: bare when it is an ASCII identifier,
/// else quoted and escaped, as `"a b"` or `"\uD800"` must be. A non-ASCII
/// identifier is quoted too, since a TypeScript built on older Unicode tables
/// may not read it.
fn member_name(name: &str) -> Cow<'_, str> {
    if name.is_ascii() && crate::type_rendering::is_identifier_name(name) {
        return Cow::Borrowed(name);
    }
    Cow::Owned(format!("\"{}\"", escape_string_literal(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_names_are_quoted_unless_identifiers() {
        let mut lone = String::new();
        crate::literal_units::push_lone_surrogate(&mut lone, 0xD800);
        assert_eq!(member_name("count"), "count");
        assert_eq!(member_name("$el_2"), "$el_2");
        assert_eq!(member_name("café"), "\"café\"");
        assert_eq!(member_name("a b"), "\"a b\"");
        assert_eq!(member_name("0"), "\"0\"");
        assert_eq!(member_name(&lone), "\"\\uD800\"");
    }

    #[test]
    fn destructured_display_names_are_valid_and_distinct() {
        let params = [
            Param::new("#pattern_p_0", Type::Number),
            Param::new("arg0", Type::Number),
            Param::new("", Type::Number),
            Param::new("#pattern_p_3", Type::Number),
        ];
        let doc = crate::doc(
            FileId(0),
            "/** Names.\n * @param class Reserved.\n * @param arg0 Existing.\n * @param arg0.x Property.\n * @param pair Pair.\n * @param pair Duplicate.\n */",
        );
        assert_eq!(
            parameter_display_names(&params, doc.as_ref()),
            ["arg0_", "arg0", "pair", "arg3"]
        );
        assert_eq!(
            params_str(&params, doc.as_ref()),
            "arg0_: number, arg0: number, pair: number, arg3: number"
        );
        assert_eq!(
            ts_params_str(&params, doc.as_ref()),
            "arg0_: number, arg0: number, pair: number, arg3: number"
        );
    }

    #[test]
    fn catalog_filters_before_counting_omitted_entries() {
        let extra = (0..CATALOG_LIMIT)
            .map(|index| CatalogEntry {
                name: format!("@pied-piper/package{index}"),
                source: "registry".into(),
                description: String::new(),
            })
            .collect();
        let catalog = catalog_filtered(extra, |name| !name.starts_with("submilli:"));
        assert_eq!(catalog.entries.len(), CATALOG_LIMIT);
        assert_eq!(catalog.remaining, 0);
        assert!(
            catalog
                .entries
                .iter()
                .all(|entry| entry.name.starts_with("@pied-piper/"))
        );
    }

    #[test]
    fn agent_declarations_omit_capability_metadata_without_changing_docs_or_symbols() {
        let mut defs = crate::compile_package(
            "@test/notes",
            crate::ModulePath::from("lib"),
            &[crate::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source: r#"
                    /** Read a note.
                     * @param path The note path.
                     * @capability notes.test/read { path }
                     * @capability notes.test/audit
                     * @returns The note.
                     */
                    export function read(path: string): string { return path; }
                    export interface Notes {
                        /** @capability notes.test/read */
                        read(): string;
                    }
                    export class Client {
                        /** Read through a client. Requires approval.
                         * @capability notes.test/read */
                        read(): string { return "note"; }
                        /** @capability notes.test/write */
                        static write(): void {}
                    }
                "#,
            }],
            &[],
        )
        .unwrap()
        .declaration;
        let ValueKind::Function { doc: Some(doc), .. } =
            &mut defs.values.get_mut("read").unwrap().kind
        else {
            panic!("read has documentation");
        };
        // The same text is legitimate prose when it is not a capability tag.
        doc.summary
            .push_str("\n@capability is metadata, not a parameter.");
        let original = defs.clone();
        let author = render_declarations(&defs);
        let agent = render_declarations_for(&defs, DocAudience::Agent);
        for capability in ["notes.test/read", "notes.test/audit", "notes.test/write"] {
            assert!(
                author.contains(&format!("@capability {capability}")),
                "{author}"
            );
            assert!(
                !agent.contains(&format!("@capability {capability}")),
                "{agent}"
            );
        }
        for preserved in [
            "@capability is metadata, not a parameter.",
            "@param path The note path.",
            "@returns The note.",
            "Requires approval.",
            "function read(path: string): string;",
            "read(): string;",
            "static write(): void;",
        ] {
            assert!(agent.contains(preserved), "{agent}");
        }
        assert!(!agent.contains("/**\n */"), "{agent}");
        assert!(!agent.contains("/**\n   */"), "{agent}");
        assert_eq!(defs, original);
        assert_eq!(render_declarations(&defs), author);
    }

    #[test]
    fn stdlib_agent_docs_and_bare_names_omit_capability_metadata() {
        let view = Stdlib::core().view(&Unscoped);
        for name in view.names() {
            let author = view.docs(name).unwrap();
            let agent = view.docs_for(name, DocAudience::Agent).unwrap();
            assert!(
                !agent.declarations.contains(" * @capability "),
                "{name}: {}",
                agent.declarations
            );
            assert_eq!(agent.description, author.description);
            assert_eq!(agent.name, author.name);
        }
        let BareNameMatch::Unique(agent) =
            view.match_bare_name_for("http", &[], DocAudience::Agent)
        else {
            panic!("http uniquely names submilli:http");
        };
        assert!(!agent.declarations.contains("@capability"));
        assert!(
            view.docs("submilli:http")
                .unwrap()
                .declarations
                .contains("@capability http.get")
        );
    }

    #[test]
    fn http_docs_render_signatures() {
        let doc = docs("submilli:http").expect("http module");
        assert_eq!(doc.name, "submilli:http");
        assert!(!doc.description.is_empty());
        assert!(doc.declarations.contains("function get("));
        assert!(doc.declarations.contains("function post("));
        assert!(doc.declarations.contains("@capability http.get"));
        assert!(doc.declarations.contains("@capability http.download"));
    }

    #[test]
    fn fs_and_package_configuration_docs_render_capabilities() {
        let fs = docs("submilli:fs").expect("fs module");
        assert!(fs.declarations.contains("@capability fs.read"));
        assert!(fs.declarations.contains("@capability fs.write"));
        assert!(fs.declarations.contains("@capability fs.list"));

        let secrets = docs("submilli:secrets").expect("secrets module");
        assert!(secrets.declarations.contains("@capability secrets.get"));
        let variables = docs("submilli:variables").expect("variables module");
        assert!(variables.declarations.contains("@capability variables.get"));
        assert!(
            variables
                .declarations
                .contains("get(name: string): string | undefined")
        );
    }

    #[test]
    fn security_is_not_user_facing() {
        assert!(docs("submilli:security").is_none());
        assert!(!search("").iter().any(|m| m.name == INTERNAL_MODULE));
    }

    #[test]
    fn search_matches_symbol_names() {
        let hits = search("sha256");
        assert!(
            hits.iter().any(|m| m.name == "submilli:crypto"),
            "{:?}",
            names(&hits)
        );
    }

    #[test]
    fn empty_query_lists_all_user_modules() {
        let names = names(&search(""));
        assert!(names.contains(&"submilli:crypto".to_string()));
        assert!(names.contains(&"submilli:http".to_string()));
        assert!(!names.contains(&INTERNAL_MODULE.to_string()));
    }

    fn names(hits: &[ModuleSummary]) -> Vec<String> {
        hits.iter().map(|m| m.name.clone()).collect()
    }

    #[test]
    fn builtins_lists_headline_types_and_namespaces() {
        let b = builtins();
        for expected in ["Array", "Map", "Set", "String", "Number", "Error"] {
            assert!(
                b.types.contains(&expected.to_string()),
                "missing {expected}"
            );
        }
        // Plumbing and flattened namespace members stay out of the catalog.
        for hidden in [
            "ArrayConstructor",
            "ErrorConstructor",
            "TypeErrorConstructor",
            "Console",
            "Iterator",
            "Temporal#Instant",
        ] {
            assert!(!b.types.contains(&hidden.to_string()), "leaked {hidden}");
        }
        for ns in ["Math", "Temporal", "JSON"] {
            assert!(
                b.namespaces.contains(&ns.to_string()),
                "missing namespace {ns}"
            );
        }
    }

    #[test]
    fn every_builtin_has_renderable_docs() {
        let b = builtins();
        for name in b.types.iter().chain(b.namespaces.iter()) {
            assert!(
                builtin_docs(name).is_some_and(|d| !d.is_empty()),
                "no docs for built-in {name}"
            );
        }
    }

    #[test]
    fn dotted_path_returns_the_member_slice() {
        let slice = builtin_docs("Temporal.Instant").expect("Temporal.Instant");
        // The binding, the interface, and the constructor side — the whole
        // slice, not whichever map is walked first.
        assert!(slice.contains("const Instant: Temporal.InstantConstructor;"));
        assert!(slice.contains("class Instant {"));
        assert!(slice.contains("interface InstantConstructor {"));
        // Wrapped in its namespace, so the reader learns `Temporal.Instant.from`.
        assert!(slice.starts_with("namespace Temporal {"), "{slice}");
        // Doc comments survive the slice.
        assert!(slice.contains("A point in time, to nanosecond precision"));
        // Members of sibling types stay out.
        assert!(!slice.contains("interface ZonedDateTime {"), "{slice}");

        let full = builtin_docs("Temporal").expect("Temporal");
        assert!(
            slice.len() * 4 < full.len(),
            "slice {} vs full {}",
            slice.len(),
            full.len()
        );
    }

    #[test]
    fn dotted_path_resolves_nested_namespaces_and_values() {
        let now = builtin_docs("Temporal.Now").expect("Temporal.Now");
        assert!(now.starts_with("namespace Temporal {"));
        assert!(now.contains("namespace Now {"));
        assert!(now.contains("function instant(): Temporal.Instant;"));

        let one = builtin_docs("Temporal.Now.instant").expect("Temporal.Now.instant");
        assert!(one.contains("function instant(): Temporal.Instant;"));
        assert!(!one.contains("plainDateISO"), "{one}");

        let max = builtin_docs("Math.max").expect("Math.max");
        assert!(max.contains("function max("), "{max}");
        assert!(!max.contains("function min("), "{max}");

        let parse = builtin_docs("JSON.parse").expect("JSON.parse");
        assert!(parse.contains("parse(text: string): unknown;"), "{parse}");
        assert!(!parse.contains("stringify("), "{parse}");
    }

    #[test]
    fn dotted_path_resolves_members_of_a_type_head() {
        // `isArray` lives on the constructor side; the stub names that owner
        // rather than pretending the member sits on `Array` itself.
        let is_array = builtin_docs("Array.isArray").expect("Array.isArray");
        assert!(
            is_array.starts_with("interface ArrayConstructor"),
            "{is_array}"
        );
        assert!(is_array.contains("isArray"));

        let repeat = builtin_docs("String.repeat").expect("String.repeat");
        assert!(repeat.starts_with("interface String"), "{repeat}");
        assert!(
            repeat.contains("repeat(count: number): string;"),
            "{repeat}"
        );

        // A type reached through a namespace is not itself a namespace, so it
        // must not gain a `namespace Instant {` wrapper.
        let from = builtin_docs("Temporal.Instant.from").expect("Temporal.Instant.from");
        assert!(from.starts_with("namespace Temporal {"), "{from}");
        assert!(from.contains("interface InstantConstructor {"), "{from}");
        assert!(!from.contains("namespace Instant"), "{from}");
    }

    #[test]
    fn every_member_a_miss_names_is_itself_resolvable() {
        // The miss message is a repair instruction: if it names a member, that
        // member must resolve. This closes the loop over every TypeKind, so a
        // kind the member renderer does not handle cannot pass unnoticed.
        let b = builtins();
        for name in b.types.iter().chain(b.namespaces.iter()) {
            let BuiltinLookup::UnknownMember { members, .. } =
                builtin_lookup(&format!("{name}.__definitely_not_a_member"))
            else {
                continue;
            };
            for member in members {
                let path = format!("{name}.{member}");
                assert!(
                    matches!(builtin_lookup(&path), BuiltinLookup::Found(_)),
                    "`{path}` is offered as a member of `{name}` but does not resolve"
                );
            }
        }
    }

    #[test]
    fn unknown_member_lists_the_members_that_exist() {
        let BuiltinLookup::UnknownMember {
            path,
            member,
            members,
        } = builtin_lookup("Temporal.Foo")
        else {
            panic!("expected an unknown-member miss");
        };
        assert_eq!(path, "Temporal");
        assert_eq!(member, "Foo");
        assert!(members.contains(&"Instant".to_string()));
        assert!(members.contains(&"Now".to_string()));
        // Constructor plumbing is bound to its base name already.
        assert!(
            !members.contains(&"InstantConstructor".to_string()),
            "{members:?}"
        );

        // A value is a leaf: it reports having no members rather than the
        // enclosing namespace's.
        let BuiltinLookup::UnknownMember { path, members, .. } = builtin_lookup("Math.max.foo")
        else {
            panic!("expected an unknown-member miss");
        };
        assert_eq!(path, "Math.max");
        assert!(members.is_empty());
    }

    #[test]
    fn a_bad_member_is_reported_against_its_full_path() {
        for (query, expected_path) in [
            ("Temporal.Instant.nope", "Temporal.Instant"),
            ("Temporal.Now.nope", "Temporal.Now"),
            ("Array.nope", "Array"),
            ("Temporal.Instant.from.x", "Temporal.Instant.from"),
            // A deep path rooted at a top-level type reports the member that
            // actually failed, not the one that resolved.
            ("Array.isArray.foo", "Array.isArray"),
        ] {
            let BuiltinLookup::UnknownMember { path, member, .. } = builtin_lookup(query) else {
                panic!("expected an unknown-member miss for {query}");
            };
            assert_eq!(path, expected_path, "for {query}");
            assert!(!member.is_empty(), "for {query}");
        }
    }

    #[test]
    fn unknown_head_is_not_an_unknown_member() {
        assert_eq!(builtin_lookup("Bogus.Thing"), BuiltinLookup::Unknown);
        // The internal flattening separator stays rejected.
        assert_eq!(builtin_lookup("Temporal#Instant"), BuiltinLookup::Unknown);
        assert_eq!(builtin_lookup(""), BuiltinLookup::Unknown);
    }

    #[test]
    fn plain_names_are_unchanged_and_segments_are_case_insensitive() {
        // Every catalog name still renders, and a namespace still renders whole.
        let full = builtin_docs("Temporal").expect("Temporal");
        assert!(full.starts_with("namespace Temporal {"));
        for member in ["Instant", "ZonedDateTime", "PlainDate", "Duration"] {
            assert!(
                full.contains(&format!("class {member} {{")),
                "missing {member}"
            );
        }
        assert_eq!(
            builtin_docs("temporal.instant"),
            builtin_docs("Temporal.Instant")
        );
        // A trailing dot is absorbed rather than rejected.
        assert_eq!(builtin_docs("Temporal."), builtin_docs("Temporal"));
    }

    #[test]
    fn resolve_prefers_a_module_then_falls_back_to_builtins() {
        assert!(matches!(resolve("submilli:http"), Resolution::Module(_)));
        assert!(matches!(resolve("Temporal"), Resolution::Builtin { .. }));
        assert!(matches!(
            resolve("Temporal.Instant"),
            Resolution::Builtin { .. }
        ));
        assert!(matches!(
            resolve("Temporal.Foo"),
            Resolution::UnknownMember { .. }
        ));
        assert!(matches!(resolve("nope"), Resolution::Unknown));
        assert!(matches!(resolve("submilli:security"), Resolution::Unknown));
    }

    #[test]
    fn suggest_reaches_past_bare_edit_distance() {
        let extra = vec!["@mcp/linear".to_string()];
        // A name written without its scheme is the likeliest package typo and
        // sits 9 edits from the full name, far outside any threshold.
        assert_eq!(suggest("http", &extra).as_deref(), Some("submilli:http"));
        // Two characters is below the edit-distance guard, but an exact tail is
        // not a guess: `fs` is `submilli:fs`.
        assert_eq!(suggest("fs", &extra).as_deref(), Some("submilli:fs"));
        assert_eq!(suggest("FS", &extra).as_deref(), Some("submilli:fs"));
        assert_eq!(suggest("htp", &extra).as_deref(), Some("submilli:http"));
        assert_eq!(suggest("linear", &extra).as_deref(), Some("@mcp/linear"));
        // A dotted miss is matched on its head alone.
        assert_eq!(suggest("Temporel", &extra).as_deref(), Some("Temporal"));
        assert_eq!(
            suggest("Temporel.Instant", &extra).as_deref(),
            Some("Temporal")
        );
        assert_eq!(suggest("Aray", &extra).as_deref(), Some("Array"));
        assert_eq!(suggest("zzzzzzzzz", &extra), None);
        // Internal plumbing never surfaces as a candidate, even when the query
        // is its exact name — the public `secrets` module is offered instead.
        assert_ne!(
            suggest(INTERNAL_MODULE, &[]).as_deref(),
            Some(INTERNAL_MODULE)
        );
    }

    #[test]
    fn a_deliberately_omitted_global_points_at_its_replacement() {
        // `Date` is two edits from `Math` and eight from `Temporal`, so edit
        // distance alone sends the model to arithmetic.
        assert_eq!(suggest("Date", &[]).as_deref(), Some("Temporal"));
        assert_eq!(suggest("date", &[]).as_deref(), Some("Temporal"));
        assert_eq!(builtin_lookup("Date"), BuiltinLookup::Unknown);
    }

    #[test]
    fn a_bare_stdlib_name_is_that_module_and_says_the_asked_name_is_wrong() {
        let view = Stdlib::core().view(&crate::docs_view::Unscoped);
        let BareNameMatch::Unique(doc) = view.match_bare_name("fs", &[]) else {
            panic!("fs is the tail of submilli:fs");
        };
        assert_eq!(doc.name, "submilli:fs");
        let BareNameMatch::Unique(doc) = view.match_bare_name("FS", &[]) else {
            panic!("the tail match is case-insensitive");
        };
        assert_eq!(doc.name, "submilli:fs");
        // A name already written as a package name, or a member path, is not a
        // forgotten prefix.
        assert!(matches!(
            view.match_bare_name("submilli:fs", &[]),
            BareNameMatch::Miss
        ));
        assert!(matches!(
            view.match_bare_name("fs.readText", &[]),
            BareNameMatch::Miss
        ));
        assert!(matches!(
            view.match_bare_name("nope", &[]),
            BareNameMatch::Miss
        ));
        // A second package with the same tail must not be hidden behind the
        // standard-library module.
        let BareNameMatch::Ambiguous(names) = view.match_bare_name("fs", &["@acme/fs".to_string()])
        else {
            panic!("two packages share the tail");
        };
        assert_eq!(
            names,
            vec!["@acme/fs".to_string(), "submilli:fs".to_string()]
        );
        let note = bare_name_note("fs", "submilli:fs");
        assert!(note.contains("submilli:fs"), "{note}");
        assert!(note.contains("Do not import `fs`"), "{note}");
        assert!(note.contains("does not exist"), "{note}");
    }

    #[test]
    fn suggest_declines_degenerate_and_self_queries() {
        // `closest_match` floors its threshold at 2 edits, so without a length
        // guard any short query lands on an unrelated name.
        for q in ["", ".", "a", "xy"] {
            assert_eq!(suggest(q, &[]), None, "for {q:?}");
        }
        // An empty leading segment is skipped rather than matched on.
        assert_eq!(suggest(".Temporel", &[]).as_deref(), Some("Temporal"));
        // A name that resolved nowhere is never its own repair.
        let declared = vec!["@pied-piper/mypkg".to_string()];
        assert_eq!(suggest("@pied-piper/mypkg", &declared), None);
    }

    #[test]
    fn catalog_is_summary_only_and_bounded() {
        let stdlib = catalog(Vec::new());
        assert_eq!(stdlib.remaining, 0);
        assert!(stdlib.entries.iter().all(|e| e.source == SOURCE_STDLIB));
        assert!(stdlib.entries.iter().any(|e| e.name == "submilli:http"));
        assert!(stdlib.entries.iter().all(|e| !e.description.is_empty()));
        assert!(!stdlib.entries.iter().any(|e| e.name == INTERNAL_MODULE));

        let extra: Vec<CatalogEntry> = (0..CATALOG_LIMIT)
            .map(|i| CatalogEntry {
                name: format!("@pied-piper/p{i}"),
                source: "registry".to_string(),
                description: "x".to_string(),
            })
            .collect();
        let big = catalog(extra);
        assert_eq!(big.entries.len(), CATALOG_LIMIT);
        assert_eq!(big.remaining, stdlib.entries.len());
    }

    #[test]
    fn miss_messages_name_the_repair() {
        let msg = unknown_member_message("Temporal", "Foo", &["Instant".into(), "Now".into()]);
        assert!(msg.contains("Temporal"), "{msg}");
        assert!(msg.contains("Instant, Now"), "{msg}");
        let leaf = unknown_member_message("Math.max", "foo", &[]);
        assert!(leaf.contains("no members"), "{leaf}");
        // A `source` tag is a machine field; the prose must say it out loud.
        assert!(builtin_no_import_note("Temporal").contains("import"));
    }

    /// Every package any embedder can enable, so the declaration checks below
    /// cover the optional packages too.
    fn every_package() -> Stdlib {
        crate::stdlib::OptionalPackage::ALL
            .iter()
            .fold(Stdlib::core(), |set, package| set.with(*package))
    }

    #[test]
    fn stdlib_capability_tags_parse_cleanly() {
        for module in user_modules(every_package()) {
            for symbol in module.values.values() {
                let Some(doc) = value_doc(&symbol.kind) else {
                    continue;
                };
                for cap in &doc.capabilities {
                    assert!(
                        cap.diagnostics.is_empty(),
                        "{}.{}: {:?}",
                        module.package_name,
                        symbol.name,
                        cap.diagnostics
                    );
                }
            }
        }
    }

    #[test]
    fn every_importable_stdlib_symbol_has_docs() {
        for module in user_modules(every_package()) {
            for symbol in module.values.values() {
                assert!(
                    value_doc(&symbol.kind).is_some(),
                    "{}.{} is missing docs",
                    module.package_name,
                    symbol.name
                );
            }
            for symbol in module.types.values() {
                assert!(
                    type_doc(&symbol.kind).is_some(),
                    "{}.{} is missing docs",
                    module.package_name,
                    symbol.name
                );
            }
        }
    }

    #[test]
    fn builtin_docs_print_a_call_signature_without_a_name() {
        let docs = builtin_docs("Number").expect("Number built-in");
        assert!(docs.contains("  (value?: "), "{docs}");
        let docs = builtin_docs("RegExp").expect("RegExp built-in");
        assert!(docs.contains("  new ("), "{docs}");
    }

    #[test]
    fn builtin_docs_print_a_built_in_class_without_its_internal_slot() {
        let docs = builtin_docs("Map").expect("Map built-in");
        assert!(
            docs.contains("class Map<K = unknown, V = unknown> {"),
            "{docs}"
        );
        assert!(docs.contains("  constructor(entries?: "), "{docs}");
        assert!(docs.contains("  static groupBy<K, T>("), "{docs}");
        assert!(!docs.contains("[[MapData]]"), "{docs}");
    }

    /// SUB-2592: a built-in class's field named `[[Name]]` is a `private`
    /// internal slot, the form `package_declaration::is_internal_slot` names,
    /// so no front end shows it as part of the TypeScript surface.
    #[test]
    fn every_built_in_internal_slot_follows_the_contract_rule() {
        use crate::package_declaration::{is_internal_slot, is_internal_slot_name};
        let mut slots = Vec::new();
        let packages = every_package()
            .package_declarations()
            .into_iter()
            .chain([prelude_package_declaration()]);
        for module in packages {
            for symbol in module.types.values() {
                let TypeKind::Class {
                    fields,
                    accessors,
                    static_accessors,
                    methods,
                    ..
                } = &symbol.kind
                else {
                    continue;
                };
                let owner = symbol.mangled_name.as_str();
                assert!(crate::mangle::is_builtin_name(owner), "{owner}");
                for (name, field) in fields {
                    if name.starts_with("[[") || name.ends_with("]]") {
                        assert!(
                            is_internal_slot(owner, name, field),
                            "{owner}.{name}: a slot-like field must be a private `[[Name]]`"
                        );
                        slots.push(format!("{}.{name}", symbol.name));
                    }
                }
                for name in methods
                    .keys()
                    .map(String::as_str)
                    .chain(accessors.iter().map(crate::AccessorSig::name))
                    .chain(static_accessors.iter().map(|sa| sa.accessor.name()))
                {
                    assert!(
                        !is_internal_slot_name(name),
                        "{owner}.{name}: a slot is a field"
                    );
                }
            }
        }
        slots.sort();
        assert_eq!(
            slots,
            [
                "Map.[[MapData]]",
                "RegExp.[[RegExpMatcher]]",
                "Set.[[SetData]]",
                "Temporal.Duration.[[TemporalValue]]",
                "Temporal.Instant.[[TemporalValue]]",
                "Temporal.PlainDate.[[TemporalValue]]",
                "Temporal.PlainDateTime.[[TemporalValue]]",
                "Temporal.PlainMonthDay.[[TemporalValue]]",
                "Temporal.PlainTime.[[TemporalValue]]",
                "Temporal.PlainYearMonth.[[TemporalValue]]",
                "Temporal.ZonedDateTime.[[TemporalValue]]"
            ]
        );
    }

    #[test]
    fn builtin_docs_folds_constructor_into_array() {
        let docs = builtin_docs("Array").expect("Array built-in");
        assert!(docs.contains("interface Array<"));
        assert!(docs.contains("interface ArrayConstructor"));
        assert!(docs.contains("const Array: ArrayConstructor;"));
        // The checker rejects `new Array(…)`, so the docs don't offer it.
        assert!(!docs.contains("new <T>("), "{docs}");
    }

    #[test]
    fn builtin_docs_show_regex_whole_match_type() {
        for name in ["RegExpMatchArray", "RegExpExecArray"] {
            let docs = builtin_docs(name).expect("regex match array built-in");
            assert!(docs.contains(&format!(
                "interface {name} extends Array<string | undefined> {{\n  \"0\": string;"
            )));
        }
    }

    #[test]
    fn builtin_docs_renders_temporal_namespace() {
        let docs = builtin_docs("Temporal").expect("Temporal built-in");
        assert!(docs.starts_with("namespace Temporal {"));
        assert!(docs.contains("interface Instant"));
        assert!(docs.contains("namespace Now {"));
        // Nested members are indented under the namespace.
        assert!(docs.contains("  interface Instant"));
        // The constructor binding comes from the namespace's own values — not
        // also synthesized by the constructor-merge (which would duplicate it).
        assert_eq!(docs.matches("const Instant").count(), 1, "{docs}");
    }

    #[test]
    fn builtin_docs_handles_json_intrinsic() {
        let docs = builtin_docs("JSON").expect("JSON built-in");
        assert!(docs.contains("parse(text: string): unknown;"), "{docs}");
        assert!(
            docs.contains("stringify(value: unknown, replacer?: null, space?: number | string | null): string;"),
            "{docs}"
        );
    }

    #[test]
    fn builtin_docs_is_case_insensitive() {
        // A lowercase name resolves to the canonically-cased built-in.
        assert_eq!(builtin_docs("array"), builtin_docs("Array"));
        assert_eq!(builtin_docs("temporal"), builtin_docs("Temporal"));
        assert_eq!(builtin_docs("json"), builtin_docs("JSON"));
        // Constructor-suffixed lookup folds in case-insensitively too.
        assert_eq!(builtin_docs("ARRAY"), builtin_docs("Array"));
    }

    #[test]
    fn builtin_docs_unknown_is_none() {
        assert!(builtin_docs("Promise").is_none());
        assert!(builtin_docs("Temporal#Instant").is_none());
    }

    #[test]
    fn packages_d_ts_imports_the_types_a_package_borrows() {
        let mut package = PackageDeclaration::with_package("@pied-piper/files");
        let download = crate::stdlib::http::package_declaration()
            .values
            .get("download")
            .expect("submilli:http declares download")
            .clone();
        package.values.insert("fetch".to_string(), download);

        let docs = render_packages_d_ts(&[&package], &[]);

        assert!(docs.starts_with("declare module \"@pied-piper/files\" {\n"));
        assert!(docs.contains("  import type { DownloadResult } from \"submilli:http\";\n"));
        assert!(docs.contains("  import type { DownloadOptions } from \"submilli:http\";\n"));
        assert!(!docs.contains("import type { Response }"));
    }

    #[test]
    fn a_borrowed_type_is_imported_from_its_own_module_when_others_share_its_name() {
        // `submilli:session` and `@pied-piper/other` export a `Page` too; the
        // reference's mangled name picks the leaf's.
        let mut leaf = PackageDeclaration::with_package("@pied-piper/leaf");
        leaf.types
            .insert("Page".to_string(), alias_symbol("@pied-piper/leaf", "Page"));
        let mut other = PackageDeclaration::with_package("@pied-piper/other");
        other.types.insert(
            "Page".to_string(),
            alias_symbol("@pied-piper/other", "Page"),
        );
        let mut mid = PackageDeclaration::with_package("@pied-piper/mid");
        let page = reference(
            "@pied-piper/leaf",
            crate::mangle::package_symbol("@pied-piper/leaf", "Page"),
            "Page",
        );
        mid.values.insert(
            "page".to_string(),
            const_symbol("@pied-piper/mid", "page", page),
        );

        let docs = render_packages_d_ts(&[&leaf, &other, &mid], &[]);

        assert!(docs.contains("  import type { Page } from \"@pied-piper/leaf\";\n"));
        assert!(!docs.contains("from \"submilli:session\""));
        assert!(!docs.contains("from \"@pied-piper/other\""));
    }

    fn alias_symbol(package: &str, name: &str) -> crate::TypeSymbol {
        crate::TypeSymbol {
            name: name.to_string(),
            mangled_name: crate::mangle::package_symbol(package, name),
            declaration_span: crate::Span::at(crate::FileId(0)),
            kind: crate::TypeKind::Alias {
                generics: Default::default(),
                ty: Type::Number,
                doc: None,
            },
            type_only: false,
        }
    }

    fn const_symbol(package: &str, name: &str, ty: Type) -> ValueSymbol {
        ValueSymbol {
            name: name.to_string(),
            mangled_name: crate::mangle::package_symbol(package, name),
            declaration_span: crate::Span::at(crate::FileId(0)),
            kind: ValueKind::Const { ty, doc: None },
            type_only: false,
        }
    }

    fn reference(package: &str, mangled: crate::MangledName, local_name: &str) -> Type {
        Type::alias_ref(
            crate::types::Package(package.to_string()),
            local_name,
            mangled,
            Vec::new(),
        )
    }

    #[test]
    fn an_aliased_type_is_imported_under_the_name_the_text_uses() {
        let mut leaf = PackageDeclaration::with_package("@pied-piper/leaf");
        leaf.types
            .insert("Page".to_string(), alias_symbol("@pied-piper/leaf", "Page"));
        let mut mid = PackageDeclaration::with_package("@pied-piper/mid");
        let page = reference(
            "@pied-piper/leaf",
            crate::mangle::package_symbol("@pied-piper/leaf", "Page"),
            "LeafPage",
        );
        mid.values.insert(
            "page".to_string(),
            const_symbol("@pied-piper/mid", "page", page),
        );

        let docs = render_packages_d_ts(&[&mid], &[&leaf]);

        assert!(docs.contains("  import type { Page as LeafPage } from \"@pied-piper/leaf\";\n"));
        assert!(!docs.contains("declare module \"@pied-piper/leaf\""));
    }

    #[test]
    fn a_type_reexported_from_an_internal_module_is_imported_from_the_package() {
        let mut leaf = PackageDeclaration::with_package("@pied-piper/leaf");
        leaf.types.insert(
            "Status".to_string(),
            alias_symbol("@pied-piper/leaf", "Status"),
        );
        let mut mid = PackageDeclaration::with_package("@pied-piper/mid");
        let status = reference(
            "@pied-piper/leaf",
            crate::mangle::package_module_symbol("@pied-piper/leaf", "model", "Status"),
            "Status",
        );
        mid.values.insert(
            "status".to_string(),
            const_symbol("@pied-piper/mid", "status", status),
        );

        let docs = render_packages_d_ts(&[&leaf, &mid], &[]);

        assert!(docs.contains("  import type { Status } from \"@pied-piper/leaf\";\n"));
    }

    #[test]
    fn only_the_rendered_declarations_bring_imports() {
        let mut mid = PackageDeclaration::with_package("@pied-piper/mid");
        let response = reference(
            "submilli:http",
            crate::mangle::package_symbol("submilli:http", "Response"),
            "Response",
        );
        mid.runtime_globals.insert(
            crate::mangle::package_symbol("@pied-piper/mid", "hidden"),
            response.clone(),
        );

        let docs = render_packages_d_ts(&[&mid], &[]);

        assert!(!docs.contains("import type"), "{docs}");
    }

    #[test]
    fn a_value_named_like_a_borrowed_interface_leaves_its_import() {
        // TypeScript keeps a type and a value of one name apart, so the
        // interface still needs its import next to the package's own value.
        let download = reference(
            "submilli:http",
            crate::mangle::package_symbol("submilli:http", "DownloadResult"),
            "DownloadResult",
        );
        let mut mid = PackageDeclaration::with_package("@pied-piper/mid");
        mid.values.insert(
            "DownloadResult".to_string(),
            const_symbol("@pied-piper/mid", "DownloadResult", download),
        );

        let docs = render_packages_d_ts(&[&mid], &[]);

        assert!(
            docs.contains("  import type { DownloadResult } from \"submilli:http\";\n"),
            "{docs}"
        );
    }

    #[test]
    fn type_arguments_bring_imports_and_alias_bodies_do_not() {
        let mut leaf = PackageDeclaration::with_package("@pied-piper/leaf");
        leaf.types
            .insert("Page".to_string(), alias_symbol("@pied-piper/leaf", "Page"));
        leaf.types
            .insert("Item".to_string(), alias_symbol("@pied-piper/leaf", "Item"));
        let mut mid = PackageDeclaration::with_package("@pied-piper/mid");
        let item = reference(
            "@pied-piper/leaf",
            crate::mangle::package_symbol("@pied-piper/leaf", "Item"),
            "Item",
        );
        let page_of_items = Type::alias_ref(
            crate::types::Package("@pied-piper/leaf".to_string()),
            "Page",
            crate::mangle::package_symbol("@pied-piper/leaf", "Page"),
            vec![Type::Array(Box::new(item))],
        );
        mid.values.insert(
            "page".to_string(),
            const_symbol("@pied-piper/mid", "page", page_of_items),
        );
        // A resolved alias renders as its name; what it stands for doesn't
        // appear in the text.
        let response = reference(
            "submilli:http",
            crate::mangle::package_symbol("submilli:http", "Response"),
            "Response",
        );
        let wrapped = Type::Alias {
            mangled: crate::mangle::package_symbol("@pied-piper/leaf", "Item"),
            package: crate::types::Package("@pied-piper/leaf".to_string()),
            name: "Item".to_string(),
            args: Vec::new(),
            ty: Box::new(response),
        };
        mid.values.insert(
            "item".to_string(),
            const_symbol("@pied-piper/mid", "item", wrapped),
        );

        let docs = render_packages_d_ts(&[&mid], &[&leaf]);

        assert!(docs.contains("  import type { Page } from \"@pied-piper/leaf\";\n"));
        assert!(docs.contains("  import type { Item } from \"@pied-piper/leaf\";\n"));
        assert!(!docs.contains("Response"), "{docs}");
    }

    fn class_symbol(
        package: &str,
        name: &str,
        extends: Option<crate::ClassExtends>,
    ) -> crate::TypeSymbol {
        crate::TypeSymbol {
            name: name.to_string(),
            mangled_name: crate::mangle::package_symbol(package, name),
            declaration_span: crate::Span::at(crate::FileId(0)),
            kind: TypeKind::Class {
                abstract_class: false,
                generics: Default::default(),
                fields: BTreeMap::new(),
                narrowing_checks: BTreeMap::new(),
                methods: BTreeMap::new(),
                method_visibility: BTreeMap::new(),
                accessors: Vec::new(),
                constructor: Vec::new(),
                constructor_visibility: crate::Visibility::Public,
                statics: BTreeMap::new(),
                static_visibility: BTreeMap::new(),
                static_fields: BTreeMap::new(),
                static_accessors: Vec::new(),
                extends,
                implements: Vec::new(),
                doc: None,
            },
            type_only: false,
        }
    }

    fn inheritance_package(
        name: &str,
        source: &str,
        dependencies: &[&PackageDeclaration],
    ) -> PackageDeclaration {
        crate::compile_package(
            name,
            crate::ModulePath::from("lib"),
            &[crate::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source,
            }],
            dependencies,
        )
        .unwrap_or_else(|errors| panic!("{errors:#?}"))
        .declaration
    }

    #[test]
    fn editor_predicates_preserve_enum_members_and_callable_binders() {
        // Editor declarations must retain bounds longer than the diagnostic display budget.
        let bound = "x".repeat(70_000);
        let source = r#"
            export enum Kind { Choice, Score }
            export function isChoice(kind: Kind): kind is Kind.Choice {
                return kind === Kind.Choice;
            }
            export function isIdentity(value: unknown): value is <T extends "BOUND">(item: T) => T {
                return false;
            }
        "#
        .replace("BOUND", &bound);
        let defs = inheritance_package("@test/guards", &source, &[]);
        let editor = render_packages_d_ts(&[&defs], &[]);
        assert!(editor.contains("kind is Kind.Choice;"));
        assert!(editor.contains(&format!(r#"value is <T extends "{bound}">(arg0: T) => T;"#)));
    }

    #[test]
    fn signatures_and_quoted_method_names_render_as_typescript_reads_them() {
        let defs = inheritance_package(
            "@test/signatures",
            r#"
            export interface Made { id: number; }
            export interface Factory {
              (id: number): Made;
              new (id: number): Made;
              "new"(id: number): string;
              "@call"(): number;
            }
        "#,
            &[],
        );
        let d_ts = render_packages_d_ts(&[&defs], &[]);
        let declarations = render_declarations_for(&defs, DocAudience::Author);
        for docs in [&d_ts, &declarations] {
            assert!(docs.contains("  (id: number): Made;\n"), "{docs}");
            assert!(docs.contains("  new (id: number): Made;\n"), "{docs}");
            assert!(docs.contains("  \"new\"(id: number): string;\n"), "{docs}");
            assert!(docs.contains("  \"@call\"(): number;\n"), "{docs}");
        }
    }

    #[test]
    fn interface_bases_survive_serialization_and_rendering() {
        let defs = inheritance_package(
            "@test/bases",
            r#"
            export interface Named { name: string; }
            export interface Age { age: number; }
            export interface Pet extends Named, Age { species: string; }
            export interface Generic<T> { value: T; }
            export interface Box<T> extends Generic<T>, Partial<Named> { other: T; }
            export type Both = { name: string; age: number; };
            export interface Aliased extends Both { active: boolean; }
            export interface Picked extends Pick<Named, "name"> { age: number; }
            export interface OptionalBox<T> extends Partial<Generic<T>> { other: T; }
        "#,
            &[],
        );
        let TypeKind::Interface {
            extends,
            properties,
            ..
        } = &defs.types["Pet"].kind
        else {
            panic!("interface");
        };
        assert_eq!(
            extends.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["Named", "Age"]
        );
        assert!(properties.contains_key("name") && properties.contains_key("age"));
        let TypeKind::Interface { extends, .. } = &defs.types["Box"].kind else {
            panic!("interface");
        };
        assert_eq!(extends[0].to_string(), "Generic<T>");
        assert!(
            matches!(&extends[0], Type::InterfaceRef { args, .. } if args == &[Type::TypeVar("T".into())])
        );
        let json = serde_json::to_value(&defs).unwrap();
        assert!(
            json["types"]["Named"]["kind"]["Interface"]
                .get("extends")
                .is_none(),
            "{json}"
        );
        let restored: PackageDeclaration = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(restored, defs);
        for rendered in [
            render_declarations(&restored),
            render_packages_d_ts(&[&restored], &[]),
        ] {
            for header in [
                "interface Pet extends Named, Age",
                "interface Box<T> extends Generic<T>, Partial<Named>",
                "interface OptionalBox<T> extends Partial<Generic<T>>",
                "interface Aliased extends Both",
                "interface Picked extends Pick<Named, \"name\">",
            ] {
                assert!(rendered.contains(header), "missing {header}: {rendered}");
            }
        }
        let mut legacy = json;
        legacy["types"]["Pet"]["kind"]["Interface"]
            .as_object_mut()
            .unwrap()
            .remove("extends");
        let legacy: PackageDeclaration = serde_json::from_value(legacy).unwrap();
        assert!(
            matches!(&legacy.types["Pet"].kind, TypeKind::Interface { extends, .. } if extends.is_empty())
        );
    }

    #[test]
    fn interface_bases_accept_imported_object_intersections() {
        let mut base = PackageDeclaration::with_package("@test/intersection");
        let mut alias = alias_symbol("@test/intersection", "Both");
        if let TypeKind::Alias { ty, .. } = &mut alias.kind {
            *ty = Type::intersection(vec![
                Type::Object {
                    fields: BTreeMap::from([(
                        "name".into(),
                        crate::ObjectField::required(Type::String),
                    )]),
                    index: None,
                    more_indexes: Vec::new(),
                },
                Type::Object {
                    fields: BTreeMap::from([(
                        "age".into(),
                        crate::ObjectField::required(Type::Number),
                    )]),
                    index: None,
                    more_indexes: Vec::new(),
                },
            ]);
        }
        base.types.insert("Both".into(), alias);
        let derived = inheritance_package(
            "@test/derived",
            r#"
            import { Both } from "@test/intersection";
            export interface Child extends Both { active: boolean; }
        "#,
            &[&base],
        );
        let TypeKind::Interface {
            extends,
            properties,
            ..
        } = &derived.types["Child"].kind
        else {
            panic!("interface");
        };
        assert_eq!(extends[0].to_string(), "Both");
        assert_eq!(properties["name"].ty, Type::String);
        assert_eq!(properties["age"].ty, Type::Number);
        assert!(
            render_packages_d_ts(&[&derived], &[&base]).contains("interface Child extends Both")
        );
    }

    #[test]
    fn interface_intersection_bases_keep_generic_methods() {
        let mut base = inheritance_package(
            "@test/methods",
            "export interface Methods { identity<T>(value: T): T; }",
            &[],
        );
        let method_ref = Type::interface_ref(
            crate::Package("@test/methods".into()),
            "Methods",
            base.types["Methods"].mangled_name.clone(),
            vec![],
        );
        let mut alias = alias_symbol("@test/methods", "Both");
        if let TypeKind::Alias { ty, .. } = &mut alias.kind {
            *ty = Type::intersection(vec![
                method_ref,
                Type::Object {
                    fields: BTreeMap::from([(
                        "tag".into(),
                        crate::ObjectField::required(Type::String),
                    )]),
                    index: None,
                    more_indexes: Vec::new(),
                },
            ]);
        }
        base.types.insert("Both".into(), alias);
        let derived = inheritance_package(
            "@test/derived",
            r#"
            import { Both } from "@test/methods";
            export interface Child extends Both {}
            export function use(value: Child): number { return value.identity(3); }
        "#,
            &[&base],
        );
        let TypeKind::Interface {
            methods,
            properties,
            ..
        } = &derived.types["Child"].kind
        else {
            panic!("interface");
        };
        assert_eq!(methods["identity"].generics.len(), 1);
        assert!(!properties.contains_key("identity"));
    }

    #[test]
    fn interface_intersection_bases_keep_narrowed_properties_in_retained_shape() {
        let mut base = PackageDeclaration::with_package("@test/intersection");
        let mut alias = alias_symbol("@test/intersection", "Both");
        if let TypeKind::Alias { ty, .. } = &mut alias.kind {
            *ty = Type::intersection(
                [Type::Number, Type::union(vec![Type::Number, Type::String])]
                    .into_iter()
                    .map(|ty| Type::Object {
                        fields: BTreeMap::from([("x".into(), crate::ObjectField::required(ty))]),
                        index: None,
                        more_indexes: Vec::new(),
                    })
                    .collect(),
            );
        }
        base.types.insert("Both".into(), alias);
        let derived = inheritance_package(
            "@test/derived",
            r#"
            import { Both } from "@test/intersection";
            export interface Child extends Both {}
        "#,
            &[&base],
        );
        let TypeKind::Interface {
            extends,
            properties,
            ..
        } = &derived.types["Child"].kind
        else {
            panic!("interface");
        };
        assert_eq!(properties["x"].ty, Type::Number);
        let Type::Object { fields, .. } = extends[0].peel() else {
            panic!("resolved data intersection");
        };
        assert_eq!(fields["x"].ty, Type::Number);
    }

    #[test]
    fn raw_interface_bases_render_as_fresh_generic_aliases() {
        let mut defs = inheritance_package(
            "@test/raw",
            "export type __submilli_Raw_base0 = number; export interface Raw<T> { own: T; }",
            &[],
        );
        let TypeKind::Interface { extends, .. } = &mut defs.types.get_mut("Raw").unwrap().kind
        else {
            panic!("interface");
        };
        extends.push(Type::Object {
            fields: BTreeMap::from([(
                "value".into(),
                crate::ObjectField::required(Type::TypeVar("T".into())),
            )]),
            index: None,
            more_indexes: Vec::new(),
        });
        extends.push(Type::intersection(vec![
            Type::Object {
                fields: BTreeMap::from([("x".into(), crate::ObjectField::required(Type::Number))]),
                index: None,
                more_indexes: Vec::new(),
            },
            Type::Object {
                fields: BTreeMap::from([("y".into(), crate::ObjectField::required(Type::String))]),
                index: None,
                more_indexes: Vec::new(),
            },
        ]));
        let rendered = render_packages_d_ts(&[&defs], &[]);
        assert!(
            rendered.contains("type __submilli_Raw_base0_1<T> = { value: T }"),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "interface Raw<T> extends __submilli_Raw_base0_1<T>, __submilli_Raw_base1<T>"
            ),
            "{rendered}"
        );
        assert!(!rendered.contains("extends {"), "{rendered}");
    }

    #[test]
    fn intersection_method_overloads_keep_order_literals_and_property_signatures() {
        let mut base = inheritance_package(
            "@test/overloads",
            r#"
            export interface First { read(value: number): "first"; }
            export interface Second { read(value: number): "second"; }
            export interface Broad { pick(value: string): "broad"; }
            export interface Literal { pick(value: "special"): "literal"; }
            export interface Property { read: (value: string) => string; }
        "#,
            &[],
        );
        for (name, operands) in [
            ("AB", vec!["First", "Second"]),
            ("BA", vec!["Second", "First"]),
            ("Special", vec!["Broad", "Literal"]),
            ("Mixed", vec!["First", "Property"]),
        ] {
            let ty = Type::intersection(
                operands
                    .into_iter()
                    .map(|name| {
                        Type::interface_ref(
                            crate::Package("@test/overloads".into()),
                            name,
                            base.types[name].mangled_name.clone(),
                            vec![],
                        )
                    })
                    .collect(),
            );
            let mut alias = alias_symbol("@test/overloads", name);
            if let TypeKind::Alias { ty: body, .. } = &mut alias.kind {
                *body = ty;
            }
            base.types.insert(name.into(), alias);
        }
        let derived = inheritance_package(
            "@test/derived",
            r#"
            import { AB, BA, Special, Mixed } from "@test/overloads";
            export interface Forward extends AB {}
            export interface Backward extends BA {}
            export interface Specialized extends Special {}
            export interface CallableProperty extends Mixed {}
            export function first(value: Forward): "first" { return value.read(1); }
            export function second(value: Backward): "second" { return value.read(1); }
            export function literal(value: Specialized): "literal" { return value.pick("special"); }
            export function number(value: CallableProperty): "first" { return value.read(1); }
            export function string(value: CallableProperty): string { return value.read("ok"); }
        "#,
            &[&base],
        );
        let restored: PackageDeclaration =
            serde_json::from_str(&serde_json::to_string(&derived).unwrap()).unwrap();
        let TypeKind::Interface { methods, .. } = &restored.types["Forward"].kind else {
            panic!("interface");
        };
        assert_eq!(methods["read"].overloads.len(), 1);
        let rendered = render_packages_d_ts(&[&restored], &[&base]);
        assert!(
            rendered.contains("read(value: number): \"first\";"),
            "{rendered}"
        );
        assert!(
            rendered.contains("read(value: number): \"second\";"),
            "{rendered}"
        );
    }

    #[test]
    fn optional_overloaded_chain_method_keeps_its_optional_call_guard() {
        let mut base = inheritance_package(
            "@test/optional-overloads",
            "export interface Operations { run(value: number): number; }",
            &[],
        );
        let TypeKind::Interface { methods, .. } =
            &mut base.types.get_mut("Operations").unwrap().kind
        else {
            panic!("interface");
        };
        methods.get_mut("run").unwrap().optional = true;
        methods
            .get_mut("run")
            .unwrap()
            .overloads
            .push(crate::MethodOverload {
                generics: Default::default(),
                params: vec![crate::Param::new("value", Type::String)],
                ret: Type::String,
                predicate: None,
            });
        inheritance_package(
            "@test/optional-caller",
            r#"
            import { Operations } from "@test/optional-overloads";
            export function call(operations: Operations): number | undefined {
                return operations.run?.(1);
            }
            "#,
            &[&base],
        );
    }

    #[test]
    fn interface_instance_unions_combine_every_overload_return() {
        let mut base = inheritance_package(
            "@test/union-overloads",
            r#"export interface Box<T> { value: T; read(): boolean; }"#,
            &[],
        );
        let TypeKind::Interface {
            methods,
            properties,
            ..
        } = &mut base.types.get_mut("Box").unwrap().kind
        else {
            panic!("interface");
        };
        methods
            .get_mut("read")
            .unwrap()
            .overloads
            .push(crate::MethodOverload {
                generics: Default::default(),
                params: vec![crate::Param::new(
                    "value",
                    Type::StringLiteral("value".into()),
                )],
                ret: properties["value"].ty.clone(),
                predicate: None,
            });
        inheritance_package(
            "@test/valid",
            r#"
            import { Box } from "@test/union-overloads";
            export function read(value: Box<number> | Box<string>): number | string { return value.read("value"); }
            export function chained(value: Box<number> | Box<string>): number | string { return value?.read("value"); }
        "#,
            &[&base],
        );
        let errors = crate::compile_package(
            "@test/invalid",
            crate::ModulePath::from("lib"),
            &[crate::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source: r#"
                    import { Box } from "@test/union-overloads";
                    export function wrong(value: Box<number> | Box<string>): number { return value.read("value"); }
                "#,
            }],
            &[&base],
        ).expect_err("every union arm contributes its overload result");
        assert!(
            errors
                .iter()
                .any(|error| error.severity == crate::Severity::Error),
            "{errors:?}"
        );
    }

    #[test]
    fn overloaded_recursive_method_relations_are_coinductive() {
        let mut base = inheritance_package(
            "@test/recursive",
            r#"
            export interface A { next(value: A): A; }
            export interface B { next(value: B): B; }
        "#,
            &[],
        );
        for name in ["A", "B"] {
            let TypeKind::Interface { methods, .. } = &mut base.types.get_mut(name).unwrap().kind
            else {
                panic!("interface");
            };
            methods
                .get_mut("next")
                .unwrap()
                .overloads
                .push(crate::MethodOverload {
                    generics: Default::default(),
                    params: vec![crate::Param::new("value", Type::Number)],
                    ret: Type::Number,
                    predicate: None,
                });
        }
        inheritance_package(
            "@test/use",
            r#"
            import { A, B } from "@test/recursive";
            export function convert(value: A): B { return value; }
        "#,
            &[&base],
        );
    }

    #[test]
    fn method_local_generics_shadow_receiver_parameters_in_overloads() {
        let mut base = inheritance_package(
            "@test/shadow",
            "export interface Box<T> { read<U>(value: U): U; }",
            &[],
        );
        let TypeKind::Interface { methods, .. } = &mut base.types.get_mut("Box").unwrap().kind
        else {
            panic!("interface");
        };
        let method = methods.get_mut("read").unwrap();
        method.generics = crate::GenericParameters::unconstrained(vec!["T".into()]);
        method.params[0].ty = Type::TypeVar("T".into());
        method.ret = Type::TypeVar("T".into());
        method.overloads.push(crate::MethodOverload {
            generics: Default::default(),
            params: vec![crate::Param::new("value", Type::Boolean)],
            ret: Type::Boolean,
            predicate: None,
        });
        inheritance_package(
            "@test/use",
            r#"
            import { Box } from "@test/shadow";
            export function string(value: Box<number>): string { return value.read("ok"); }
        "#,
            &[&base],
        );
    }

    #[test]
    fn generic_method_bounds_do_not_reuse_an_outer_parameter_identity() {
        let source = r#"
            export interface Source<T> { read<V extends number>(value: V): V; }
            export interface Target<T> { read<U extends T>(value: U): U; }
            export function invalid<T>(value: Source<T>): Target<T> { return value; }
        "#;
        let errors = crate::compile_package(
            "@test/bounds",
            crate::ModulePath::from("lib"),
            &[crate::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source,
            }],
            &[],
        )
        .expect_err("number-constrained method cannot promise every outer parameter");
        assert!(
            errors
                .iter()
                .any(|error| error.severity == crate::Severity::Error)
        );
    }

    #[test]
    fn callable_property_cannot_satisfy_a_universal_generic_overload() {
        let mut base = inheritance_package(
            "@test/obligations",
            r#"
            export interface Wide { read(value: unknown): unknown; }
            export interface Generic { read<T>(value: T): T; }
            export interface Property { read: (value: unknown) => unknown; }
        "#,
            &[],
        );
        let body = Type::intersection(
            ["Wide", "Generic"]
                .into_iter()
                .map(|name| {
                    Type::interface_ref(
                        crate::Package("@test/obligations".into()),
                        name,
                        base.types[name].mangled_name.clone(),
                        vec![],
                    )
                })
                .collect(),
        );
        let mut alias = alias_symbol("@test/obligations", "Both");
        if let TypeKind::Alias { ty, .. } = &mut alias.kind {
            *ty = body;
        }
        base.types.insert("Both".into(), alias);
        let source = r#"
            import { Both, Property } from "@test/obligations";
            interface Target extends Both {}
            export function invalid(value: Property): Target { return value; }
        "#;
        let errors = crate::compile_package(
            "@test/use",
            crate::ModulePath::from("lib"),
            &[crate::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source,
            }],
            &[&base],
        )
        .expect_err("unknown-returning property cannot preserve every T");
        assert!(
            errors
                .iter()
                .any(|error| error.severity == crate::Severity::Error)
        );
    }

    #[test]
    fn generic_source_methods_do_not_stand_for_plain_ones() {
        // A generic method takes its type arguments by position, so it can't
        // stand for one without type parameters, even when they are unused
        // in its signature: its body may still test them (SUB-2137).
        let errors = crate::compile_package(
            "@test/unused",
            crate::ModulePath::from("lib"),
            &[crate::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source: r#"
            export interface Source { read<T extends string>(value: number): number; }
            export interface Target { read(value: number): number; }
            export function convert(value: Source): Target { return value; }
        "#,
            }],
            &[],
        )
        .expect_err("a generic method can't stand for a plain one");
        assert!(
            format!("{errors:?}").contains("Type 'Source' is not assignable to type 'Target'."),
            "{errors:#?}"
        );
    }

    #[test]
    fn callable_interface_properties_satisfy_generic_method_obligations() {
        let mut base = inheritance_package(
            "@test/callable",
            r#"
            export interface FunctionValue { (value: unknown): unknown; }
            export interface Source { read: FunctionValue; }
            export interface Target { read<T>(value: T): T; }
        "#,
            &[],
        );
        // Generic call signatures are supplied by the external front end;
        // Submilli's source parser still rejects that spelling.
        let TypeKind::Interface {
            call: Some(call), ..
        } = &mut base.types.get_mut("FunctionValue").unwrap().kind
        else {
            panic!("callable interface");
        };
        call.generics = crate::GenericParameters::unconstrained(vec!["T".into()]);
        call.params[0].ty = Type::TypeVar("T".into());
        call.ret = Type::TypeVar("T".into());
        inheritance_package(
            "@test/use",
            r#"
            import { Source, Target } from "@test/callable";
            export function convert(value: Source): Target { return value; }
        "#,
            &[&base],
        );
    }

    #[test]
    fn shadowed_method_parameters_do_not_determine_receiver_variance() {
        let mut base = inheritance_package(
            "@test/variance",
            "export interface Box<T> { read<U>(value: U): U; }",
            &[],
        );
        let TypeKind::Interface { methods, .. } = &mut base.types.get_mut("Box").unwrap().kind
        else {
            panic!("interface");
        };
        let read = methods.get_mut("read").unwrap();
        read.generics = crate::GenericParameters::unconstrained(vec!["T".into()]);
        read.params[0].ty = Type::TypeVar("T".into());
        read.ret = Type::TypeVar("T".into());
        read.overloads.push(crate::MethodOverload {
            generics: Default::default(),
            params: vec![crate::Param::new("value", Type::Boolean)],
            ret: Type::Boolean,
            predicate: None,
        });
        inheritance_package(
            "@test/use",
            r#"
            import { Box } from "@test/variance";
            export function convert(value: Box<string>): Box<number> { return value; }
        "#,
            &[&base],
        );
    }

    #[test]
    fn overloaded_callable_value_constraints_are_enforced_in_assignments_and_bases() {
        let mut base = inheritance_package(
            "@test/tagged",
            r#"
            export interface Strings { read(value: string): string; }
            export interface Numbers { read(value: number): number; }
            export interface Tag { read: { tag: string }; }
            export interface OptionalTag { read?: { tag: string }; }
        "#,
            &[],
        );
        for (name, operands) in [
            ("Plain", vec!["Strings", "Numbers"]),
            ("Required", vec!["Strings", "OptionalTag"]),
            ("Tagged", vec!["Strings", "Numbers", "Tag"]),
        ] {
            let body = Type::intersection(
                operands
                    .into_iter()
                    .map(|name| {
                        Type::interface_ref(
                            crate::Package("@test/tagged".into()),
                            name,
                            base.types[name].mangled_name.clone(),
                            vec![],
                        )
                    })
                    .collect(),
            );
            let mut alias = alias_symbol("@test/tagged", name);
            if let TypeKind::Alias { ty, .. } = &mut alias.kind {
                *ty = body;
            }
            base.types.insert(name.into(), alias);
        }
        for source in [
            r#"
            import { Required } from "@test/tagged";
            interface Target extends Required {}
            class Empty {}
            export function invalid(value: Empty): Target { return value; }
        "#,
            r#"
            import { Plain, Tagged } from "@test/tagged";
            interface Source extends Plain {} interface Target extends Tagged {}
            export function invalid(value: Source): Target { return value; }
        "#,
            r#"
            import { Plain, Tagged } from "@test/tagged";
            export interface Conflicted extends Tagged, Plain {}
        "#,
        ] {
            let errors = crate::compile_package(
                "@test/use",
                crate::ModulePath::from("lib"),
                &[crate::PackageSourceModule {
                    path: crate::ModulePath::from("lib"),
                    source,
                }],
                &[&base],
            )
            .expect_err("missing callable-value tag must fail");
            assert!(
                errors
                    .iter()
                    .any(|error| error.severity == crate::Severity::Error),
                "{errors:?}"
            );
        }
        let derived = inheritance_package(
            "@test/valid",
            r#"
            import { Tagged, Required } from "@test/tagged";
            export interface RequiredTarget extends Required {}
            export interface Target extends Tagged {}
            export function direct(value: Target): string { return value.read("ok"); }
            export function optional(value: Target): string { return value.read?.("ok"); }
        "#,
            &[&base],
        );
        let rendered = render_packages_d_ts(&[&derived], &[&base]);
        assert!(!rendered.contains("read?:"), "{rendered}");
        assert!(
            rendered.contains(
                "read: { (value: string): string; (value: number): number; } & { tag: string }"
            ),
            "{rendered}"
        );
    }

    #[test]
    fn recursive_callable_value_constraints_preserve_nominal_back_edges() {
        let mut base = inheritance_package(
            "@test/recursive-callable",
            "export interface F { (): number; f(): number; }",
            &[],
        );
        let recursive = Type::interface_ref(
            crate::Package("@test/recursive-callable".into()),
            "F",
            base.types["F"].mangled_name.clone(),
            vec![],
        );
        let TypeKind::Interface { properties, .. } = &mut base.types.get_mut("F").unwrap().kind
        else {
            panic!("interface");
        };
        properties.insert(
            "f".into(),
            crate::PropertySig {
                ty: recursive,
                intrinsic: false,
                optional: false,
                readonly: false,
                doc: None,
            },
        );
        inheritance_package(
            "@test/use",
            r#"
            import { F } from "@test/recursive-callable";
            export interface Derived extends F {}
            export function call(value: Derived): number { return value.f(); }
        "#,
            &[&base],
        );
    }

    #[test]
    fn interface_bases_bring_imports_even_without_inherited_members() {
        let base = inheritance_package("@test/base", "export interface Empty<T> {}", &[]);
        let derived = inheritance_package(
            "@test/derived",
            r#"
            import { Empty } from "@test/base";
            export interface Child<T> extends Empty<T> { value: T; }
        "#,
            &[&base],
        );
        let rendered = render_packages_d_ts(&[&derived], &[&base]);
        assert!(
            rendered.contains("import type { Empty } from \"@test/base\";"),
            "{rendered}"
        );
        assert!(
            rendered.contains("interface Child<T> extends Empty<T>"),
            "{rendered}"
        );
    }

    #[test]
    fn a_class_renders_and_imports_its_parent() {
        let mut leaf = PackageDeclaration::with_package("@pied-piper/leaf");
        leaf.types.insert(
            "Base".to_string(),
            class_symbol("@pied-piper/leaf", "Base", None),
        );
        leaf.types
            .insert("Item".to_string(), alias_symbol("@pied-piper/leaf", "Item"));
        let item = reference(
            "@pied-piper/leaf",
            crate::mangle::package_symbol("@pied-piper/leaf", "Item"),
            "Item",
        );
        let extends = crate::ClassExtends {
            parent: crate::mangle::package_symbol("@pied-piper/leaf", "Base"),
            args: vec![item],
        };
        let mut sub = class_symbol("@pied-piper/mid", "Sub", Some(extends));
        if let TypeKind::Class { fields, .. } = &mut sub.kind {
            // A private member isn't rendered, so its type isn't imported.
            let response = reference(
                "submilli:http",
                crate::mangle::package_symbol("submilli:http", "Response"),
                "Response",
            );
            fields.insert(
                "hidden".to_string(),
                crate::FieldSig {
                    ty: response,
                    visibility: crate::Visibility::Private,
                    readonly: false,
                    optional: false,
                    method: false,
                    over_prototype: false,
                    abstract_property: false,
                    doc: None,
                    private_name: false,
                    inherited_from: None,
                },
            );
        }
        let mut mid = PackageDeclaration::with_package("@pied-piper/mid");
        mid.types.insert("Sub".to_string(), sub);

        let docs = render_packages_d_ts(&[&mid], &[&leaf]);

        assert!(
            docs.contains("  import type { Base } from \"@pied-piper/leaf\";\n"),
            "{docs}"
        );
        assert!(
            docs.contains("  import type { Item } from \"@pied-piper/leaf\";\n"),
            "{docs}"
        );
        assert!(
            docs.contains("  export class Sub extends Base<Item> {"),
            "{docs}"
        );
        assert!(!docs.contains("Response"), "{docs}");
    }

    fn subclass_of(package: &str, name: &str, parent: crate::MangledName) -> crate::TypeSymbol {
        class_symbol(package, name, Some(crate::ClassExtends::plain(parent)))
    }

    /// `@pied-piper/leaf` and `@pied-piper/other`, which each export a class `Base`.
    fn two_bases() -> (PackageDeclaration, PackageDeclaration) {
        let mut leaf = PackageDeclaration::with_package("@pied-piper/leaf");
        leaf.types.insert(
            "Base".to_string(),
            class_symbol("@pied-piper/leaf", "Base", None),
        );
        let mut other = PackageDeclaration::with_package("@pied-piper/other");
        other.types.insert(
            "Base".to_string(),
            class_symbol("@pied-piper/other", "Base", None),
        );
        (leaf, other)
    }

    #[test]
    fn a_parent_named_like_a_local_value_is_imported_under_another_name() {
        let (leaf, _) = two_bases();
        let mut package = PackageDeclaration::with_package("@pied-piper/shadowed");
        package.values.insert(
            "Base".to_string(),
            const_symbol("@pied-piper/shadowed", "Base", Type::Number),
        );
        let base = crate::mangle::package_symbol("@pied-piper/leaf", "Base");
        package.types.insert(
            "Sub".to_string(),
            subclass_of("@pied-piper/shadowed", "Sub", base),
        );

        let docs = render_packages_d_ts(&[&package], &[&leaf]);

        assert!(
            docs.contains("  import type { Base as Base1 } from \"@pied-piper/leaf\";\n"),
            "{docs}"
        );
        assert!(
            docs.contains("  export class Sub extends Base1 {"),
            "{docs}"
        );
    }

    #[test]
    fn parents_that_share_a_public_name_get_different_local_names() {
        let (leaf, other) = two_bases();
        let mut package = PackageDeclaration::with_package("@pied-piper/both");
        package.types.insert(
            "A".to_string(),
            subclass_of(
                "@pied-piper/both",
                "A",
                crate::mangle::package_symbol("@pied-piper/leaf", "Base"),
            ),
        );
        package.types.insert(
            "B".to_string(),
            subclass_of(
                "@pied-piper/both",
                "B",
                crate::mangle::package_symbol("@pied-piper/other", "Base"),
            ),
        );

        let docs = render_packages_d_ts(&[&package], &[&leaf, &other]);

        assert!(
            docs.contains("  import type { Base } from \"@pied-piper/leaf\";\n"),
            "{docs}"
        );
        assert!(
            docs.contains("  import type { Base as Base1 } from \"@pied-piper/other\";\n"),
            "{docs}"
        );
        assert!(docs.contains("  export class A extends Base {"), "{docs}");
        assert!(docs.contains("  export class B extends Base1 {"), "{docs}");
    }

    #[test]
    fn a_parent_already_imported_under_an_alias_keeps_it() {
        let (leaf, _) = two_bases();
        let base = crate::mangle::package_symbol("@pied-piper/leaf", "Base");
        let mut package = PackageDeclaration::with_package("@pied-piper/aliased");
        package.values.insert(
            "base".to_string(),
            const_symbol(
                "@pied-piper/aliased",
                "base",
                reference("@pied-piper/leaf", base.clone(), "LB"),
            ),
        );
        package.types.insert(
            "Sub".to_string(),
            subclass_of("@pied-piper/aliased", "Sub", base),
        );

        let docs = render_packages_d_ts(&[&package], &[&leaf]);

        assert!(
            docs.contains("  import type { Base as LB } from \"@pied-piper/leaf\";\n"),
            "{docs}"
        );
        assert!(docs.contains("  export class Sub extends LB {"), "{docs}");
        assert!(!docs.contains("import type { Base }"), "{docs}");
    }

    #[test]
    fn a_class_extending_a_builtin_error_renders_its_parent_as_the_global() {
        let error = builtin_package_declaration()
            .types
            .get("Error")
            .expect("the prelude declares Error")
            .mangled_name
            .clone();
        let mut package = PackageDeclaration::with_package("@pied-piper/errors");
        package.types.insert(
            "BillingError".to_string(),
            subclass_of("@pied-piper/errors", "BillingError", error),
        );

        let docs = render_packages_d_ts(&[&package], &[]);

        assert!(
            docs.contains("  export class BillingError extends Error {"),
            "{docs}"
        );
        assert!(!docs.contains("import type"), "{docs}");
    }

    #[test]
    fn a_package_value_named_like_the_global_parent_leaves_the_class_without_it() {
        let error = builtin_package_declaration()
            .types
            .get("Error")
            .expect("the prelude declares Error")
            .mangled_name
            .clone();
        let mut package = PackageDeclaration::with_package("@pied-piper/errors");
        package.values.insert(
            "Error".to_string(),
            const_symbol("@pied-piper/errors", "Error", Type::Number),
        );
        package.types.insert(
            "BillingError".to_string(),
            subclass_of("@pied-piper/errors", "BillingError", error),
        );

        let docs = render_packages_d_ts(&[&package], &[]);

        assert!(docs.contains("  export class BillingError {"), "{docs}");
    }

    #[test]
    fn flat_declaration_uses_typescript_receiver_depth_and_utility() {
        let lib = render_lib_submilli_d_ts();
        assert!(
            lib.contains("flat<A, D extends number = 1>(this: A, depth?: D): FlatArray<A, D>[];")
        );
        assert!(lib.contains("type FlatArray<Arr, Depth extends number> ="));
        assert!(lib.contains("Arr extends ReadonlyArray<infer InnerArr>"));
        assert!(lib.contains("interface ReadonlyArray<T> {"));
        let BuiltinLookup::Found(array) = builtin_lookup("Array") else {
            panic!("Array must be a built-in");
        };
        assert!(array.contains(ARRAY_FLAT_DECLARATION));
    }

    #[test]
    fn readonly_collections_in_editor_declarations_are_not_circular() {
        let lib = render_lib_submilli_d_ts();
        for (name, args, base) in [("ReadonlyMap", "K, V", "Map"), ("ReadonlySet", "T", "Set")] {
            assert!(!lib.contains(&format!("type {name}<{args}> = {name}<{args}>")));
            assert!(lib.contains(&format!("type {name}<{args}> = Omit<{base}<{args}>,")));
        }
        assert!(lib.contains("map: ReadonlyMap<K, V>"));
        assert!(lib.contains("set: ReadonlySet<T>"));
    }

    #[test]
    fn a_package_alias_named_readonly_map_keeps_its_own_parameters() {
        let mut alias = builtin_package_declaration()
            .types
            .remove("ReadonlyMap")
            .unwrap();
        alias.mangled_name = crate::mangle::package_symbol("@review/collections", "ReadonlyMap");
        let TypeKind::Alias { generics, ty, .. } = &mut alias.kind else {
            panic!("builtin alias");
        };
        *generics = crate::GenericParameters::unconstrained(vec!["T".into()]);
        let Type::Readonly(inner) = ty else {
            panic!("readonly collection");
        };
        let Type::ClassRef { args, .. } = inner.as_mut() else {
            panic!("Map reference");
        };
        *args = vec![Type::String, Type::TypeVar("T".into())];
        let mut package = PackageDeclaration::with_package("@review/collections");
        package.types.insert("ReadonlyMap".into(), alias);
        package.check_type_limits().unwrap();
        let declarations = render_packages_d_ts(&[&package], &[]);
        assert!(
            declarations.contains("export type ReadonlyMap<T> ="),
            "{declarations}"
        );
        assert!(
            !declarations.contains("export type ReadonlyMap<K, V>"),
            "{declarations}"
        );
    }

    #[test]
    fn global_functions_are_in_the_editor_declarations() {
        let lib = render_lib_submilli_d_ts();
        for function in [
            "parseInt(",
            "parseFloat(",
            "encodeURIComponent(",
            "encodeURI(",
            "decodeURIComponent(",
            "decodeURI(",
            "isNaN(",
            "isFinite(",
        ] {
            assert!(
                lib.contains(&format!("declare function {function}")),
                "{function}"
            );
        }
    }

    #[test]
    fn builtin_errors_extend_error_in_the_editor_declarations() {
        let lib = render_lib_submilli_d_ts();
        for class in [
            "QuotaExceededError",
            "RangeError",
            "TypeError",
            "SyntaxError",
            "URIError",
            "ReferenceError",
            "PermissionDeniedError",
            "TimeoutError",
            "MissingValueError",
            "NoAnswerError",
        ] {
            assert!(
                lib.contains(&format!("declare class {class} extends Error {{")),
                "{class}"
            );
        }
        assert!(lib.contains("declare class Error {"));
    }

    #[test]
    fn a_value_named_like_a_borrowed_class_keeps_the_class_out() {
        // A class is a value too, so importing it would clash with the const.
        let mut leaf = PackageDeclaration::with_package("@pied-piper/leaf");
        leaf.types.insert(
            "Base".to_string(),
            class_symbol("@pied-piper/leaf", "Base", None),
        );
        let base = Type::class_ref(
            crate::types::Package("@pied-piper/leaf".to_string()),
            "Base",
            crate::mangle::package_symbol("@pied-piper/leaf", "Base"),
            Vec::new(),
        );
        let mut mid = PackageDeclaration::with_package("@pied-piper/mid");
        mid.values.insert(
            "Base".to_string(),
            const_symbol("@pied-piper/mid", "Base", base),
        );

        let docs = render_packages_d_ts(&[&mid], &[&leaf]);

        assert!(!docs.contains("import type"), "{docs}");
    }

    #[test]
    fn a_package_type_named_like_a_constructor_is_an_ordinary_type() {
        let mut package = PackageDeclaration::with_package("@pied-piper/leaf");
        package.types.insert(
            "Client".to_string(),
            alias_symbol("@pied-piper/leaf", "Client"),
        );
        package.types.insert(
            "ClientConstructor".to_string(),
            alias_symbol("@pied-piper/leaf", "ClientConstructor"),
        );

        let docs = render_packages_d_ts(&[&package], &[]);

        assert!(docs.contains("  export type Client = number;"), "{docs}");
        assert!(
            docs.contains("  export type ClientConstructor = number;"),
            "{docs}"
        );
        assert!(!docs.contains("const Client"), "{docs}");
    }

    #[test]
    fn stdlib_d_ts_declares_each_user_module() {
        let docs = every_package().render_stdlib_d_ts();
        for module in user_modules(every_package()) {
            assert!(
                docs.contains(&format!("declare module \"{}\" {{", module.package_name)),
                "missing declare module for {}",
                module.package_name
            );
        }
        assert!(docs.contains("declare module \"submilli:security\" {\n"));
        assert!(docs.contains("  export function check<T>("));
        assert!(docs.contains("declare module \"submilli:uuid\" {\n"));
        assert!(docs.contains("  export function v4("));
        assert!(docs.contains("  function delete_("));
        assert!(docs.contains("  export { delete_ as delete };"));
        assert!(!docs.contains("export function delete("));
    }

    #[test]
    fn lib_submilli_d_ts_renders_ambient_builtins() {
        let docs = render_lib_submilli_d_ts();
        assert!(docs.contains("interface Array<"));
        for name in ["RegExpMatchArray", "RegExpExecArray"] {
            assert!(docs.contains(&format!(
                "interface {name} extends Array<string | undefined> {{"
            )));
            assert!(docs.contains("readonly [key: number]: string;"));
            assert!(docs.contains("\"0\": string;"));
        }
        assert!(docs.contains("interface ArrayConstructor"));
        assert!(docs.contains("declare const Array: ArrayConstructor;"));
        assert_eq!(
            docs.matches("declare const Array: ArrayConstructor;")
                .count(),
            1
        );
        assert!(docs.contains("declare const console: Console;"));
        assert!(docs.contains("declare namespace Math {"));
        assert!(docs.contains("declare namespace Temporal {"));
        assert!(docs.contains("declare const JSON: JSON;"));
        assert!(docs.contains(
            "stringify(value: unknown, replacer?: null, space?: number | string | null): string;"
        ));
        assert!(
            docs.contains("declare function assert(condition: boolean, message?: string): void;")
        );
        assert!(docs.contains("readonly length: number;"));
        assert!(docs.contains("interface IArguments {}"));
        assert!(docs.contains("declare class Error {"));
        assert!(docs.contains("static isError(value?: unknown): value is Error;"));
        assert!(!docs.contains("ErrorConstructor"));
        assert!(!docs.contains("declare const Date:"));
        assert!(!docs.contains("declare module"));
        assert!(!docs.contains("function string_concat"));
    }

    #[test]
    fn d_ts_renderer_uses_typescript_call_and_predicate_signatures() {
        let docs = render_lib_submilli_d_ts();
        assert!(docs.contains("(value?: unknown): number;"));
        assert!(docs.contains("isArray(value: unknown): value is unknown[];"));
    }

    #[test]
    fn d_ts_renderer_prints_assertion_signatures() {
        let asserts = TypePredicate {
            parameter_index: 0,
            asserted_type: Type::String,
            kind: crate::PredicateKind::Asserts,
            subject: crate::PredicateSubject::Parameter,
        };
        let truthy = TypePredicate {
            parameter_index: 0,
            asserted_type: Type::Unknown,
            kind: crate::PredicateKind::AssertsTruthy,
            subject: crate::PredicateSubject::Parameter,
        };
        let params = [Param::new("x", Type::Unknown)];
        assert_eq!(
            ts_return_type(&params, &Type::Void, Some(&asserts), None),
            "asserts x is string"
        );
        assert_eq!(
            ts_return_type(&params, &Type::Void, Some(&truthy), None),
            "asserts x"
        );
        let function = |predicate: &TypePredicate| Type::Function {
            generics: Default::default(),
            params: vec![Type::Unknown],
            ret: Box::new(Type::Void),
            predicate: Some(Box::new(predicate.clone())),
            has_rest: false,
            optional: 0,
        };
        assert_eq!(
            ts_type(&function(&asserts)),
            "(arg0: unknown) => asserts arg0 is string"
        );
        assert_eq!(
            ts_type(&function(&truthy)),
            "(arg0: unknown) => asserts arg0"
        );
    }

    #[test]
    fn d_ts_and_docs_renderers_print_this_predicate_signatures() {
        let leaf_ty = Type::ClassRef {
            mangled: crate::mangle::package_symbol("@test/tree", "Leaf"),
            package: crate::Package("@test/tree".into()),
            name: "Leaf".into(),
            args: Vec::new(),
        };
        let guard = TypePredicate {
            parameter_index: 0,
            asserted_type: leaf_ty.clone(),
            kind: crate::PredicateKind::Guard,
            subject: crate::PredicateSubject::This,
        };
        let guard_ignored_index = TypePredicate {
            parameter_index: 9,
            ..guard.clone()
        };
        let asserts = TypePredicate {
            parameter_index: 0,
            asserted_type: leaf_ty.clone(),
            kind: crate::PredicateKind::Asserts,
            subject: crate::PredicateSubject::This,
        };
        let truthy = TypePredicate {
            parameter_index: 0,
            asserted_type: Type::Unknown,
            kind: crate::PredicateKind::AssertsTruthy,
            subject: crate::PredicateSubject::This,
        };
        assert_eq!(
            ts_return_type(&[], &Type::Boolean, Some(&guard), None),
            "this is Leaf"
        );
        assert_eq!(
            ts_return_type(&[], &Type::Boolean, Some(&guard_ignored_index), None),
            "this is Leaf"
        );
        assert_eq!(
            ts_return_type(&[], &Type::Void, Some(&asserts), None),
            "asserts this is Leaf"
        );
        assert_eq!(
            ts_return_type(&[], &Type::Void, Some(&truthy), None),
            "asserts this"
        );
        let fn_ty = |predicate: &TypePredicate| Type::Function {
            generics: Default::default(),
            params: Vec::new(),
            ret: Box::new(predicate.kind.return_type()),
            predicate: Some(Box::new(predicate.clone())),
            has_rest: false,
            optional: 0,
        };
        assert_eq!(ts_type(&fn_ty(&guard)), "() => this is Leaf");
        assert_eq!(ts_type(&fn_ty(&asserts)), "() => asserts this is Leaf");
        assert_eq!(ts_type(&fn_ty(&truthy)), "() => asserts this");

        let method = |predicate: TypePredicate| crate::MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: Vec::new(),
            ret: predicate.kind.return_type(),
            predicate: Some(predicate),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
            doc: None,
        };
        let mut overloaded = method(guard.clone());
        overloaded.params = vec![Param::new("tag", Type::StringLiteral("leaf".into()))];
        overloaded.overloads = vec![crate::MethodOverload {
            generics: crate::GenericParameters::unconstrained(vec!["T".into()]),
            params: vec![Param::new("tag", Type::StringLiteral("box".into()))],
            ret: Type::Boolean,
            predicate: Some(TypePredicate {
                parameter_index: 0,
                asserted_type: Type::ClassRef {
                    mangled: crate::mangle::package_symbol("@test/tree", "Leaf"),
                    package: crate::Package("@test/tree".into()),
                    name: "Leaf".into(),
                    args: vec![Type::TypeVar("T".into())],
                },
                kind: crate::PredicateKind::Guard,
                subject: crate::PredicateSubject::This,
            }),
        }];
        let mut defs = PackageDeclaration::with_package("@test/tree");
        let methods = BTreeMap::from([
            ("isLeaf".into(), method(guard.clone())),
            ("isKind".into(), overloaded),
            ("assertLeaf".into(), method(asserts.clone())),
            ("assertTruthy".into(), method(truthy.clone())),
        ]);
        let static_guard = crate::MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![Param::new("v", Type::Unknown)],
            ret: Type::Boolean,
            predicate: Some(TypePredicate {
                parameter_index: 0,
                asserted_type: leaf_ty.clone(),
                kind: crate::PredicateKind::Guard,
                subject: crate::PredicateSubject::Parameter,
            }),
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
            doc: None,
        };
        defs.types.insert(
            "Node".into(),
            TypeSymbol {
                name: "Node".into(),
                mangled_name: crate::mangle::package_symbol("@test/tree", "Node"),
                declaration_span: Span::new(FileId(0), 0, 0).unwrap(),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: Default::default(),
                    fields: BTreeMap::new(),
                    narrowing_checks: BTreeMap::new(),
                    methods: methods.clone(),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: Vec::new(),
                    constructor_visibility: crate::Visibility::Public,
                    statics: BTreeMap::from([("isLeafValue".into(), static_guard)]),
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
        defs.types.insert(
            "INode".into(),
            TypeSymbol {
                name: "INode".into(),
                mangled_name: crate::mangle::package_symbol("@test/tree", "INode"),
                declaration_span: Span::new(FileId(0), 0, 0).unwrap(),
                kind: TypeKind::Interface {
                    extends: Vec::new(),
                    generics: Default::default(),
                    methods,
                    call: None,
                    construct: None,
                    properties: BTreeMap::new(),
                    index: None,
                    more_indexes: Vec::new(),
                    dispatch: crate::Dispatch::VTable,
                    doc: None,
                },
                type_only: false,
            },
        );
        defs.types.insert(
            "Leaf".into(),
            TypeSymbol {
                name: "Leaf".into(),
                mangled_name: crate::mangle::package_symbol("@test/tree", "Leaf"),
                declaration_span: Span::new(FileId(0), 0, 0).unwrap(),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: Default::default(),
                    fields: BTreeMap::from([(
                        "value".into(),
                        crate::FieldSig {
                            ty: Type::Number,
                            visibility: crate::Visibility::Public,
                            readonly: false,
                            optional: false,
                            method: false,
                            over_prototype: false,
                            abstract_property: false,
                            private_name: false,
                            inherited_from: None,
                            doc: None,
                        },
                    )]),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::new(),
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
                    doc: None,
                },
                type_only: false,
            },
        );

        let d_ts = render_packages_d_ts(&[&defs], &[]);
        assert!(d_ts.contains("isLeaf(): this is Leaf;"), "{d_ts}");
        assert!(
            d_ts.contains("isKind(tag: \"leaf\"): this is Leaf;"),
            "{d_ts}"
        );
        assert!(
            d_ts.contains("isKind<T>(tag: \"box\"): this is Leaf<T>;"),
            "{d_ts}"
        );
        assert!(
            d_ts.contains("assertLeaf(): asserts this is Leaf;"),
            "{d_ts}"
        );
        assert!(d_ts.contains("assertTruthy(): asserts this;"), "{d_ts}");

        let docs = render_declarations(&defs);
        assert!(docs.contains("isLeaf(): this is Leaf;"), "{docs}");
        assert!(
            docs.contains("isKind(tag: \"leaf\"): this is Leaf;"),
            "{docs}"
        );
        assert!(
            docs.contains("isKind<T>(tag: \"box\"): this is Leaf<T>;"),
            "{docs}"
        );
        assert!(
            docs.contains("assertLeaf(): asserts this is Leaf;"),
            "{docs}"
        );
        assert!(docs.contains("assertTruthy(): asserts this;"), "{docs}");

        let member = render_type_member("Node", &defs.types["Node"].kind, "isLeaf").unwrap();
        assert!(member.contains("isLeaf(): this is Leaf;"), "{member}");
        let overloaded_member =
            render_type_member("Node", &defs.types["Node"].kind, "isKind").unwrap();
        assert!(
            overloaded_member.contains("isKind(tag: \"leaf\"): this is Leaf;")
                && overloaded_member.contains("isKind<T>(tag: \"box\"): this is Leaf<T>;"),
            "{overloaded_member}"
        );
        let static_member =
            render_type_member("Node", &defs.types["Node"].kind, "isLeafValue").unwrap();
        assert!(
            static_member.contains("static isLeafValue(v: unknown): v is Leaf;"),
            "{static_member}"
        );
        let iface_member =
            render_type_member("INode", &defs.types["INode"].kind, "assertLeaf").unwrap();
        assert!(
            iface_member.contains("assertLeaf(): asserts this is Leaf;"),
            "{iface_member}"
        );
    }

    fn class_with_constructor(
        package: &str,
        name: &str,
        constructor: Vec<Param>,
        constructor_visibility: crate::Visibility,
        extends: Option<ClassExtends>,
    ) -> TypeSymbol {
        TypeSymbol {
            name: name.to_string(),
            mangled_name: crate::mangle::package_symbol(package, name),
            declaration_span: Span::new(FileId(0), 0, 0).unwrap(),
            kind: TypeKind::Class {
                abstract_class: false,
                generics: Default::default(),
                fields: BTreeMap::new(),
                narrowing_checks: BTreeMap::new(),
                methods: BTreeMap::new(),
                method_visibility: BTreeMap::new(),
                accessors: Vec::new(),
                constructor,
                constructor_visibility,
                statics: BTreeMap::new(),
                static_visibility: BTreeMap::new(),
                static_fields: BTreeMap::new(),
                static_accessors: Vec::new(),
                extends,
                implements: Vec::new(),
                doc: None,
            },
            type_only: false,
        }
    }

    #[test]
    fn a_private_constructor_stays_out_of_the_docs_and_is_protected_in_d_ts() {
        let package = "@pied-piper/shapes";
        let mut defs = PackageDeclaration::with_package(package);
        let point = class_with_constructor(
            package,
            "Point",
            vec![Param::new("secret", Type::String)],
            crate::Visibility::Private,
            None,
        );
        let labeled = class_with_constructor(
            package,
            "Labeled",
            vec![Param::new("secret", Type::String)],
            crate::Visibility::Private,
            Some(ClassExtends {
                parent: point.mangled_name.clone(),
                args: Vec::new(),
            }),
        );
        defs.types.insert("Point".to_string(), point);
        defs.types.insert("Labeled".to_string(), labeled);

        let docs = render_declarations(&defs);
        assert!(docs.contains("class Point"), "{docs}");
        assert!(!docs.contains("constructor"), "{docs}");

        // `protected`, not `private`: tsc rejects `Labeled extends Point` when
        // `Point`'s constructor is private, though Submilli allows it here.
        let d_ts = render_packages_d_ts(&[&defs], &[]);
        assert!(d_ts.contains("class Labeled extends Point"), "{d_ts}");
        assert_eq!(
            d_ts.matches("protected constructor();").count(),
            2,
            "{d_ts}"
        );
        assert!(!d_ts.contains("secret"), "{d_ts}");
    }

    #[test]
    fn constructor_visibility_round_trips_and_a_public_one_is_not_written() {
        let package = "@pied-piper/shapes";
        for visibility in [
            crate::Visibility::Private,
            crate::Visibility::Public,
            crate::Visibility::Protected,
        ] {
            let symbol = class_with_constructor(package, "Point", Vec::new(), visibility, None);
            let json = serde_json::to_string(&symbol.kind).unwrap();
            assert_eq!(
                json.contains("constructor_visibility"),
                !visibility.is_public()
            );
            let TypeKind::Class {
                constructor_visibility,
                ..
            } = serde_json::from_str::<TypeKind>(&json).unwrap()
            else {
                panic!("not a class: {json}");
            };
            assert_eq!(constructor_visibility, visibility);
        }
    }

    #[test]
    fn protected_class_members_round_trip_and_render_in_both_surfaces() {
        use crate::{AccessorSig, FieldSig, MethodSig, Visibility};

        let package = "@pied-piper/shapes";
        let protected = Visibility::Protected;
        let mut point = class_with_constructor(
            package,
            "Point",
            vec![Param::new("size", Type::Number)],
            protected,
            None,
        );
        let TypeKind::Class {
            fields,
            methods,
            method_visibility,
            accessors,
            statics,
            static_visibility,
            static_fields,
            ..
        } = &mut point.kind
        else {
            panic!("expected a class");
        };
        let field = FieldSig {
            ty: Type::Number,
            visibility: protected,
            readonly: true,
            optional: false,
            method: false,
            over_prototype: false,
            abstract_property: false,
            doc: None,
            private_name: false,
            inherited_from: None,
        };
        fields.insert("size".into(), field.clone());
        fields.insert("value".into(), field.clone());
        fields.insert(
            "adjustment".into(),
            FieldSig {
                readonly: false,
                ..field.clone()
            },
        );
        static_fields.insert("limit".into(), field);
        accessors.push(AccessorSig::Getter {
            name: "value".into(),
            ret_ty: Type::Number,
            private_name: false,
            abstract_member: false,
        });
        accessors.push(AccessorSig::Getter {
            name: "adjustment".into(),
            ret_ty: Type::Number,
            private_name: false,
            abstract_member: false,
        });
        accessors.push(AccessorSig::Setter {
            name: "adjustment".into(),
            param: Param::new("next", Type::Number),
            private_name: false,
            abstract_member: false,
        });
        let method = MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: Vec::new(),
            ret: Type::Number,
            predicate: None,
            doc: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        };
        methods.insert("area".into(), method.clone());
        method_visibility.insert("area".into(), protected);
        statics.insert("capacity".into(), method);
        static_visibility.insert("capacity".into(), protected);

        let mut defs = PackageDeclaration::with_package(package);
        defs.types.insert("Point".into(), point);
        let json = serde_json::to_string(&defs).unwrap();
        let decoded: PackageDeclaration = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.types["Point"].kind, defs.types["Point"].kind);
        let docs = render_declarations(&decoded);
        let d_ts = render_packages_d_ts(&[&decoded], &[]);
        for rendered in [&docs, &d_ts] {
            for member in [
                "protected constructor(size: number);",
                "protected readonly size: number;",
                "protected get value(): number;",
                "protected get adjustment(): number;",
                "protected set adjustment(next: number);",
                "protected static readonly limit: number;",
                "protected area(): number;",
                "protected static capacity(): number;",
            ] {
                assert!(rendered.contains(member), "missing {member} in {rendered}");
            }
        }
    }

    #[test]
    fn class_declarations_omit_private_members() {
        use crate::{FieldSig, MethodSig, Visibility};

        let field = |ty, visibility| FieldSig {
            ty,
            visibility,
            readonly: false,
            optional: false,
            method: false,
            over_prototype: false,
            abstract_property: false,
            doc: None,
            private_name: false,
            inherited_from: None,
        };
        let method = |ret| MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: Vec::new(),
            ret,
            predicate: None,
            doc: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        };

        let mut fields = BTreeMap::new();
        fields.insert("name".to_string(), field(Type::String, Visibility::Public));
        fields.insert(
            "sound".to_string(),
            field(Type::String, Visibility::Private),
        );
        let mut methods = BTreeMap::new();
        methods.insert("speak".to_string(), method(Type::String));
        methods.insert("secret".to_string(), method(Type::Number));
        let mut method_visibility = BTreeMap::new();
        method_visibility.insert("speak".to_string(), Visibility::Public);
        method_visibility.insert("secret".to_string(), Visibility::Private);

        let mut defs = PackageDeclaration::with_package("@pied-piper/zoo");
        defs.types.insert(
            "Animal".to_string(),
            TypeSymbol {
                name: "Animal".to_string(),
                mangled_name: crate::mangle::package_symbol("@pied-piper/zoo", "Animal"),
                declaration_span: Span::new(FileId(0), 0, 0).unwrap(),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: Default::default(),
                    fields,
                    narrowing_checks: BTreeMap::new(),
                    methods,
                    method_visibility,
                    accessors: Vec::new(),
                    constructor: vec![Param::new("name", Type::String)],
                    constructor_visibility: crate::Visibility::Public,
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

        let rendered = render_declarations(&defs);
        // Public surface and the constructor stay.
        assert!(rendered.contains("class Animal {"), "{rendered}");
        assert!(rendered.contains("name: string;"), "{rendered}");
        assert!(rendered.contains("speak(): string;"), "{rendered}");
        assert!(
            rendered.contains("constructor(name: string);"),
            "{rendered}"
        );
        // Private members and the `private` keyword never reach the docs.
        assert!(!rendered.contains("private "), "{rendered}");
        assert!(!rendered.contains("sound"), "{rendered}");
        assert!(!rendered.contains("secret"), "{rendered}");
    }

    #[test]
    fn class_declarations_render_accessors_faithfully() {
        use crate::{AccessorSig, FieldSig, Param, Visibility};

        // Accessors are not methods on the public surface — they render as
        // properties (or explicit get/set when read/write types differ).
        let prop = |ty: Type, readonly| FieldSig {
            ty,
            visibility: Visibility::Public,
            readonly,
            optional: false,
            method: false,
            over_prototype: false,
            abstract_property: false,
            doc: None,
            private_name: false,
            inherited_from: None,
        };
        let mut fields = BTreeMap::new();
        fields.insert("area".to_string(), prop(Type::Number, true)); // get-only
        fields.insert("size".to_string(), prop(Type::Number, false)); // get+set, same type
        fields.insert("label".to_string(), prop(Type::String, false)); // get/set, diff types
        fields.insert("secret".to_string(), prop(Type::Number, false)); // set-only

        let setter = |name: &str, ty: Type| AccessorSig::Setter {
            name: name.to_string(),
            param: Param::new("v", ty),
            private_name: false,
            abstract_member: false,
        };
        let getter = |name: &str, ty: Type| AccessorSig::Getter {
            name: name.to_string(),
            ret_ty: ty,
            private_name: false,
            abstract_member: false,
        };
        let accessors = vec![
            getter("area", Type::Number),
            getter("size", Type::Number),
            setter("size", Type::Number),
            getter("label", Type::String),
            setter("label", Type::Number),
            setter("secret", Type::Number),
        ];

        let mut defs = PackageDeclaration::with_package("@pied-piper/geo");
        defs.types.insert(
            "Shape".to_string(),
            TypeSymbol {
                name: "Shape".to_string(),
                mangled_name: crate::mangle::package_symbol("@pied-piper/geo", "Shape"),
                declaration_span: Span::new(FileId(0), 0, 0).unwrap(),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: Default::default(),
                    fields,
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::new(),
                    method_visibility: BTreeMap::new(),
                    accessors,
                    constructor: Vec::new(),
                    constructor_visibility: crate::Visibility::Public,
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

        let docs = render_declarations(&defs);
        let shape = defs.types.get("Shape").unwrap();
        let mut dts = String::new();
        render_ts_type(
            &mut dts,
            "Shape",
            "Shape",
            shape,
            "",
            "export ",
            None,
            &Default::default(),
        );
        for rendered in [&docs, &dts] {
            assert!(rendered.contains("readonly area: number;"), "{rendered}"); // get-only
            assert!(rendered.contains("size: number;"), "{rendered}"); // get+set same type
            assert!(rendered.contains("get label(): string;"), "{rendered}"); // diff types
            assert!(rendered.contains("set label(v: number);"), "{rendered}");
            assert!(rendered.contains("set secret(v: number);"), "{rendered}"); // write-only
            // Never the synthetic `get x`/`set x` *method* form.
            assert!(!rendered.contains("get area"), "{rendered}");
            assert!(!rendered.contains("get size("), "{rendered}");
        }
    }

    /// SUB-2683: a class declared `abstract` renders so, with or without an
    /// abstract member.
    #[test]
    fn abstract_classes_render_as_abstract() {
        let mut defs = crate::compile_package(
            "@test/shapes",
            crate::ModulePath::from("lib"),
            &[crate::PackageSourceModule {
                path: crate::ModulePath::from("lib"),
                source: "export class Plain { x: number = 1; }
                         export class Shape { area(): number { return 0; } }
                         export class Square extends Shape { area(): number { return 1; } }",
            }],
            &[],
        )
        .expect("package compiles")
        .declaration;
        let TypeKind::Class { abstract_class, .. } = &mut defs.types.get_mut("Plain").unwrap().kind
        else {
            panic!("a class");
        };
        *abstract_class = true;
        let TypeKind::Class { methods, .. } = &mut defs.types.get_mut("Shape").unwrap().kind else {
            panic!("a class");
        };
        methods.get_mut("area").unwrap().abstract_member = true;

        let d_ts = render_packages_d_ts(&[&defs], &[]);
        for expected in [
            "export abstract class Plain {",
            "export abstract class Shape {",
            "export class Square extends Shape {",
        ] {
            assert!(d_ts.contains(expected), "missing `{expected}` in:\n{d_ts}");
        }
        let docs = render_declarations(&defs);
        for expected in ["abstract class Plain {", "abstract class Shape {"] {
            assert!(docs.contains(expected), "missing `{expected}` in:\n{docs}");
        }
        assert!(!docs.contains("abstract class Square"), "{docs}");
    }

    /// SUB-2684: TypeScript resolves an inherited static up the `extends`
    /// chain, so a `.d.ts` leaves out the listing of one. A class whose parent
    /// the `.d.ts` can't name has no chain to resolve it through.
    #[test]
    fn inherited_statics_render_on_the_class_that_declares_them() {
        use crate::Visibility;

        let source = |base: &str| {
            format!(
                "{base} class Base {{
                   static make(): number {{ return 1; }}
                   static label: string | undefined = undefined;
                 }}
                 export class Sub extends Base {{
                   static make(): number {{ return 1; }}
                   static label: string | undefined = undefined;
                   static own(): number {{ return 2; }}
                 }}"
            )
        };
        let render = |base: &str| {
            let mut defs = crate::compile_package(
                "@test/statics",
                crate::ModulePath::from("lib"),
                &[crate::PackageSourceModule {
                    path: crate::ModulePath::from("lib"),
                    source: &source(base),
                }],
                &[],
            )
            .expect("package compiles")
            .declaration;
            let symbol = defs.types.get_mut("Sub").unwrap();
            let sub = symbol.mangled_name.clone();
            let TypeKind::Class {
                statics,
                static_fields,
                static_accessors,
                extends: Some(extends),
                ..
            } = &mut symbol.kind
            else {
                panic!("a subclass");
            };
            let inherited_from = Some(extends.parent.clone());
            statics.get_mut("make").unwrap().inherited_from = inherited_from.clone();
            static_fields.get_mut("label").unwrap().inherited_from = inherited_from.clone();
            static_accessors.push(crate::StaticAccessorSig {
                accessor: crate::AccessorSig::Getter {
                    name: "size".into(),
                    ret_ty: Type::Number,
                    private_name: false,
                    abstract_member: false,
                },
                function: crate::mangle::extend(
                    &crate::mangle::static_member(&sub, "size"),
                    "<get>",
                ),
                visibility: Visibility::Public,
                inherited_from,
                reads_this: false,
                doc: None,
            });
            let d_ts = render_packages_d_ts(&[&defs], &[]);
            let sub = d_ts.split("class Sub").nth(1).expect("`Sub` renders");
            (sub.to_owned(), render_declarations(&defs))
        };

        let members = [
            "static make(): number;",
            "static label: string | undefined;",
            "static get size(): number;",
        ];
        let (sub, docs) = render("export");
        assert!(sub.starts_with(" extends Base {"), "{sub}");
        assert!(sub.contains("static own(): number;"), "{sub}");
        for member in members {
            assert!(!sub.contains(member), "unexpected `{member}` in:\n{sub}");
        }
        // The docs name no parent, so they keep what `Sub` lists.
        let docs = docs.split("class Sub").nth(1).expect("`Sub` renders");
        for member in members {
            assert!(docs.contains(member), "missing `{member}` in:\n{docs}");
        }

        let (sub, _) = render("");
        assert!(sub.starts_with(" {"), "{sub}");
        for member in members {
            assert!(sub.contains(member), "missing `{member}` in:\n{sub}");
        }
    }

    #[test]
    fn class_declarations_render_public_statics_only() {
        use crate::{FieldSig, MethodSig, Param, Visibility};

        let method = |ret: Type| MethodSig {
            overloads: Vec::new(),
            optional: false,
            generics: Default::default(),
            params: vec![Param::new("x", Type::Number)],
            ret,
            predicate: None,
            doc: None,
            private_name: false,
            abstract_member: false,
            inherited_from: None,
            reads_this: false,
        };
        let mut statics = BTreeMap::new();
        statics.insert("make".to_string(), method(Type::Number));
        statics.insert("hidden".to_string(), method(Type::Number));
        let mut static_visibility = BTreeMap::new();
        static_visibility.insert("make".to_string(), Visibility::Public);
        static_visibility.insert("hidden".to_string(), Visibility::Private);
        let mut static_fields = BTreeMap::new();
        static_fields.insert(
            "MAX".to_string(),
            FieldSig {
                ty: Type::Number,
                visibility: Visibility::Public,
                readonly: true,
                optional: false,
                method: false,
                over_prototype: false,
                abstract_property: false,
                doc: None,
                private_name: false,
                inherited_from: None,
            },
        );
        static_fields.insert(
            "KEY".to_string(),
            FieldSig {
                ty: Type::Number,
                visibility: Visibility::Private,
                readonly: true,
                optional: false,
                method: false,
                over_prototype: false,
                abstract_property: false,
                doc: None,
                private_name: false,
                inherited_from: None,
            },
        );
        static_fields.insert(
            "count".to_string(),
            FieldSig {
                ty: Type::Number,
                visibility: Visibility::Public,
                readonly: false,
                optional: false,
                method: false,
                over_prototype: false,
                abstract_property: false,
                doc: None,
                private_name: false,
                inherited_from: None,
            },
        );
        static_fields.insert(
            "seed".to_string(),
            FieldSig {
                ty: Type::Number,
                visibility: Visibility::Private,
                readonly: false,
                optional: false,
                method: false,
                over_prototype: false,
                abstract_property: false,
                doc: None,
                private_name: false,
                inherited_from: None,
            },
        );

        let mut defs = PackageDeclaration::with_package("@pied-piper/calc");
        defs.types.insert(
            "Calc".to_string(),
            TypeSymbol {
                name: "Calc".to_string(),
                mangled_name: crate::mangle::package_symbol("@pied-piper/calc", "Calc"),
                declaration_span: Span::new(FileId(0), 0, 0).unwrap(),
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: Default::default(),
                    fields: BTreeMap::new(),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::new(),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: Vec::new(),
                    constructor_visibility: crate::Visibility::Public,
                    statics,
                    static_visibility,
                    static_fields,
                    static_accessors: Vec::new(),
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: false,
            },
        );

        let docs = render_declarations(&defs);
        let calc = defs.types.get("Calc").unwrap();
        let mut dts = String::new();
        render_ts_type(
            &mut dts,
            "Calc",
            "Calc",
            calc,
            "",
            "export ",
            None,
            &Default::default(),
        );
        for rendered in [&docs, &dts] {
            assert!(
                rendered.contains("static make(x: number): number;"),
                "{rendered}"
            );
            assert!(
                rendered.contains("static readonly MAX: number;"),
                "{rendered}"
            );
            assert!(rendered.contains("static count: number;"), "{rendered}");
            assert!(!rendered.contains("hidden"), "{rendered}");
            assert!(!rendered.contains("KEY"), "{rendered}");
            assert!(!rendered.contains("seed"), "{rendered}");
        }
    }

    #[test]
    fn a_type_re_exported_under_another_name_renders_by_that_name() {
        let model = r#"
            export interface Res { ok: boolean; }
            export type Alias = string | Res;
            export class Thing { name: string = "t"; }
            export interface Both { n: number; }
        "#;
        let lib = r#"
            export { Res as Result, Alias as Either, Thing as Item, Both, Both as Pair } from "./model";
            import { Res, Alias, Thing, Both } from "./model";
            /** Get one. @returns the result */
            export function read(): Res { return { ok: true }; }
            /** Use one. @param a the value */
            export function either(a: Alias): void { }
            /** Make one. @param r a result @returns the thing */
            export function make(r: Res): Thing { return new Thing(); }
            /** A pair. @returns it */
            export function pair(): Both { return { n: 1 }; }
            /** A list of either. */
            export type Wrapped = Res[] | Thing;
        "#;
        let defs = crate::compile_package(
            "@pied-piper/renamed",
            crate::ModulePath::from("lib"),
            &[
                crate::PackageSourceModule {
                    path: crate::ModulePath::from("lib"),
                    source: lib,
                },
                crate::PackageSourceModule {
                    path: crate::ModulePath::from("model"),
                    source: model,
                },
            ],
            &[],
        )
        .unwrap_or_else(|diagnostics| panic!("compile failed: {diagnostics:#?}"))
        .declaration;

        let docs = render_declarations(&defs);
        let d_ts = render_packages_d_ts(&[&defs], &[]);
        for rendered in [&docs, &d_ts] {
            assert!(rendered.contains("read(): Result;"), "{rendered}");
            assert!(rendered.contains("either(a: Either): void;"), "{rendered}");
            assert!(rendered.contains("make(r: Result): Item;"), "{rendered}");
            assert!(
                rendered.contains("type Either = string | Result;"),
                "{rendered}"
            );
            assert!(
                rendered.contains("type Wrapped = Result[] | Item;"),
                "{rendered}"
            );
            // Exported under two names, a reference keeps the one it uses.
            assert!(rendered.contains("pair(): Both;"), "{rendered}");
            for source_name in ["Res", "Alias", "Thing"] {
                assert!(
                    !rendered.contains(&format!("{source_name};"))
                        && !rendered.contains(&format!("{source_name}[]"))
                        && !rendered.contains(&format!("{source_name})")),
                    "{source_name} in {rendered}"
                );
            }
        }
    }

    #[test]
    fn generic_type_parameter_defaults_render_in_declarations_and_d_ts() {
        use crate::{
            Dispatch, FieldSig, FileId, GenericParameters, MethodSig, Package, Param, PropertySig,
            Span, TypeKind, TypeSymbol, ValueKind, ValueSymbol, Visibility, mangle,
        };

        let span = Span::at(FileId(0));
        let mut dep = PackageDeclaration::with_package("@test/dep");
        let item_mangled = mangle::package_symbol("@test/dep", "Item");
        dep.types.insert(
            "Item".into(),
            TypeSymbol {
                name: "Item".into(),
                mangled_name: item_mangled.clone(),
                declaration_span: span,
                kind: TypeKind::Interface {
                    extends: Vec::new(),
                    generics: GenericParameters::default(),
                    methods: BTreeMap::new(),
                    call: None,
                    construct: None,
                    properties: BTreeMap::from([(
                        "id".into(),
                        PropertySig {
                            ty: Type::String,
                            readonly: false,
                            optional: false,
                            intrinsic: false,
                            doc: None,
                        },
                    )]),
                    index: None,
                    more_indexes: Vec::new(),
                    dispatch: Dispatch::VTable,
                    doc: None,
                },
                type_only: false,
            },
        );
        let item_ref = Type::interface_ref(
            Package("@test/dep".into()),
            "Item",
            item_mangled,
            Vec::new(),
        );

        let mut defs = PackageDeclaration::with_package("@test/defaults");
        defs.types.insert(
            "Box".into(),
            TypeSymbol {
                name: "Box".into(),
                mangled_name: mangle::package_symbol("@test/defaults", "Box"),
                declaration_span: span,
                kind: TypeKind::Interface {
                    extends: Vec::new(),
                    generics: GenericParameters {
                        names: vec!["T".into()],
                        constraints: Box::default(),
                        defaults: Box::new(BTreeMap::from([("T".into(), item_ref)])),
                    },
                    methods: BTreeMap::new(),
                    call: None,
                    construct: None,
                    properties: BTreeMap::from([(
                        "value".into(),
                        PropertySig {
                            ty: Type::TypeVar("T".into()),
                            readonly: false,
                            optional: false,
                            intrinsic: false,
                            doc: None,
                        },
                    )]),
                    index: None,
                    more_indexes: Vec::new(),
                    dispatch: Dispatch::VTable,
                    doc: None,
                },
                type_only: false,
            },
        );
        defs.types.insert(
            "Pair".into(),
            TypeSymbol {
                name: "Pair".into(),
                mangled_name: mangle::package_symbol("@test/defaults", "Pair"),
                declaration_span: span,
                kind: TypeKind::Interface {
                    extends: Vec::new(),
                    generics: GenericParameters {
                        names: vec!["T".into(), "U".into()],
                        constraints: Box::new(BTreeMap::from([("T".into(), Type::String)])),
                        defaults: Box::new(BTreeMap::from([
                            ("T".into(), Type::StringLiteral("a".into())),
                            ("U".into(), Type::TypeVar("T".into())),
                        ])),
                    },
                    methods: BTreeMap::from([(
                        "swap".into(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: false,
                            generics: GenericParameters {
                                names: vec!["V".into()],
                                constraints: Box::default(),
                                defaults: Box::new(BTreeMap::from([(
                                    "V".into(),
                                    Type::TypeVar("U".into()),
                                )])),
                            },
                            params: vec![Param::new("v", Type::TypeVar("V".into()))],
                            ret: Type::TypeVar("V".into()),
                            predicate: None,
                            private_name: false,
                            abstract_member: false,
                            inherited_from: None,
                            reads_this: false,
                            doc: None,
                        },
                    )]),
                    call: None,
                    construct: None,
                    properties: BTreeMap::new(),
                    index: None,
                    more_indexes: Vec::new(),
                    dispatch: Dispatch::VTable,
                    doc: None,
                },
                type_only: false,
            },
        );
        defs.types.insert(
            "Cell".into(),
            TypeSymbol {
                name: "Cell".into(),
                mangled_name: mangle::package_symbol("@test/defaults", "Cell"),
                declaration_span: span,
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: GenericParameters {
                        names: vec!["T".into()],
                        constraints: Box::default(),
                        defaults: Box::new(BTreeMap::from([("T".into(), Type::Boolean)])),
                    },
                    fields: BTreeMap::from([(
                        "value".into(),
                        FieldSig {
                            ty: Type::TypeVar("T".into()),
                            visibility: Visibility::Public,
                            readonly: false,
                            optional: false,
                            method: false,
                            over_prototype: false,
                            abstract_property: false,
                            private_name: false,
                            inherited_from: None,
                            doc: None,
                        },
                    )]),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::new(),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: vec![Param::new("value", Type::TypeVar("T".into()))],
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
        defs.types.insert(
            "Alias".into(),
            TypeSymbol {
                name: "Alias".into(),
                mangled_name: mangle::package_symbol("@test/defaults", "Alias"),
                declaration_span: span,
                kind: TypeKind::Alias {
                    generics: GenericParameters {
                        names: vec!["T".into()],
                        constraints: Box::default(),
                        defaults: Box::new(BTreeMap::from([("T".into(), Type::Number)])),
                    },
                    ty: Type::Array(Box::new(Type::TypeVar("T".into()))),
                    doc: None,
                },
                type_only: false,
            },
        );
        defs.values.insert(
            "id".into(),
            ValueSymbol {
                name: "id".into(),
                mangled_name: mangle::package_symbol("@test/defaults", "id"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters {
                        names: vec!["T".into()],
                        constraints: Box::default(),
                        defaults: Box::new(BTreeMap::from([("T".into(), Type::String)])),
                    },
                    params: vec![Param::new("x", Type::TypeVar("T".into()))],
                    ret: Type::TypeVar("T".into()),
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        defs.values.insert(
            "fnVal".into(),
            ValueSymbol {
                name: "fnVal".into(),
                mangled_name: mangle::package_symbol("@test/defaults", "fnVal"),
                declaration_span: span,
                kind: ValueKind::Const {
                    ty: Type::Function {
                        generics: GenericParameters {
                            names: vec!["T".into()],
                            constraints: Box::default(),
                            defaults: Box::new(BTreeMap::from([("T".into(), Type::String)])),
                        },
                        params: vec![Type::TypeVar("T".into())],
                        optional: 0,
                        ret: Box::new(Type::TypeVar("T".into())),
                        predicate: None,
                        has_rest: false,
                    },
                    doc: None,
                },
                type_only: false,
            },
        );

        let docs = render_declarations(&defs);
        let d_ts = render_packages_d_ts(&[&defs], &[&dep]);
        assert!(
            d_ts.contains("import type { Item } from \"@test/dep\";"),
            "{d_ts}"
        );
        for rendered in [&docs, &d_ts] {
            assert!(rendered.contains("interface Box<T = Item>"), "{rendered}");
            assert!(
                rendered.contains("interface Pair<T extends string = \"a\", U = T>"),
                "{rendered}"
            );
            assert!(rendered.contains("swap<V = U>(v: V): V;"), "{rendered}");
            assert!(rendered.contains("class Cell<T = boolean>"), "{rendered}");
            assert!(
                rendered.contains("type Alias<T = number> = T[];"),
                "{rendered}"
            );
            assert!(
                rendered.contains("function id<T = string>(x: T): T;"),
                "{rendered}"
            );
            assert!(
                rendered.contains("const fnVal: <T = string>(arg0: T) => T;"),
                "{rendered}"
            );
        }
    }

    #[test]
    fn class_declarations_render_static_accessors_across_surfaces() {
        use crate::{AccessorSig, Param, StaticAccessorSig, Visibility, mangle};

        let span = Span::at(FileId(0));
        let mut dep = PackageDeclaration::with_package("@test/dep");
        let external_mangled = mangle::package_symbol("@test/dep", "External");
        let secret_mangled = mangle::package_symbol("@test/dep", "Secret");
        for (name, mangled) in [("External", &external_mangled), ("Secret", &secret_mangled)] {
            dep.types.insert(
                name.into(),
                TypeSymbol {
                    name: name.into(),
                    mangled_name: mangled.clone(),
                    declaration_span: span,
                    kind: TypeKind::Interface {
                        extends: Vec::new(),
                        generics: Default::default(),
                        methods: BTreeMap::new(),
                        call: None,
                        construct: None,
                        properties: BTreeMap::new(),
                        index: None,
                        more_indexes: Vec::new(),
                        dispatch: crate::Dispatch::VTable,
                        doc: None,
                    },
                    type_only: false,
                },
            );
        }
        let external_ty = Type::InterfaceRef {
            mangled: external_mangled,
            package: crate::Package("@test/dep".into()),
            name: "External".into(),
            args: Vec::new(),
        };
        let secret_ty = Type::InterfaceRef {
            mangled: secret_mangled,
            package: crate::Package("@test/dep".into()),
            name: "Secret".into(),
            args: Vec::new(),
        };
        let box_mangled = mangle::package_symbol("@test/boxes", "Box");
        let fn_name = |prop: &str, suffix: &str| {
            mangle::extend(&mangle::static_member(&box_mangled, prop), suffix)
        };
        let static_accessors = vec![
            StaticAccessorSig {
                accessor: AccessorSig::Setter {
                    name: "count".into(),
                    param: Param::new("v", Type::Number),
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("count", "<set>"),
                visibility: Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
            StaticAccessorSig {
                accessor: AccessorSig::Getter {
                    name: "count".into(),
                    ret_ty: Type::Number,
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("count", "<get>"),
                visibility: Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: crate::doc_comment::doc(FileId(0), "/** Total instances. */"),
            },
            StaticAccessorSig {
                accessor: AccessorSig::Getter {
                    name: "size".into(),
                    ret_ty: external_ty,
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("size", "<get>"),
                visibility: Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
            StaticAccessorSig {
                accessor: AccessorSig::Getter {
                    name: "label".into(),
                    ret_ty: Type::String,
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("label", "<get>"),
                visibility: Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
            StaticAccessorSig {
                accessor: AccessorSig::Setter {
                    name: "label".into(),
                    param: Param::new("n", Type::Number),
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("label", "<set>"),
                visibility: Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
            StaticAccessorSig {
                accessor: AccessorSig::Setter {
                    name: "onlySet".into(),
                    param: Param::anon(Type::Boolean),
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("onlySet", "<set>"),
                visibility: Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
            StaticAccessorSig {
                accessor: AccessorSig::Setter {
                    name: "cfg".into(),
                    param: Param::new("#pattern_p_0", Type::Number),
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("cfg", "<set>"),
                visibility: Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: crate::doc_comment::doc(FileId(0), "/** @param cfg The config. */"),
            },
            StaticAccessorSig {
                accessor: AccessorSig::Setter {
                    name: "pair".into(),
                    param: Param::new("#pattern_p_0", Type::Number),
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("pair", "<set>"),
                visibility: Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
            StaticAccessorSig {
                accessor: AccessorSig::Getter {
                    name: "prot".into(),
                    ret_ty: Type::Number,
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("prot", "<get>"),
                visibility: Visibility::Protected,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
            StaticAccessorSig {
                accessor: AccessorSig::Setter {
                    name: "prot".into(),
                    param: Param::new("v", Type::Number),
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("prot", "<set>"),
                visibility: Visibility::Protected,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
            StaticAccessorSig {
                accessor: AccessorSig::Getter {
                    name: "hidden".into(),
                    ret_ty: secret_ty.clone(),
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("hidden", "<get>"),
                visibility: Visibility::Private,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
            StaticAccessorSig {
                accessor: AccessorSig::Getter {
                    name: "#brand".into(),
                    ret_ty: secret_ty,
                    private_name: true,
                    abstract_member: false,
                },
                function: fn_name("#brand", "<get>"),
                visibility: Visibility::Private,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
            StaticAccessorSig {
                accessor: AccessorSig::Getter {
                    name: "weird key".into(),
                    ret_ty: Type::Number,
                    private_name: false,
                    abstract_member: false,
                },
                function: fn_name("weird key", "<get>"),
                visibility: Visibility::Public,
                inherited_from: None,
                reads_this: false,
                doc: None,
            },
        ];

        let mut defs = PackageDeclaration::with_package("@test/boxes");
        defs.types.insert(
            "Box".into(),
            TypeSymbol {
                name: "Box".into(),
                mangled_name: mangle::package_symbol("@test/boxes", "Box"),
                declaration_span: span,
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
                    static_accessors,
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: false,
            },
        );

        let docs = render_declarations(&defs);
        let d_ts = render_packages_d_ts(&[&defs], &[&dep]);
        assert!(
            d_ts.contains("import type { External } from \"@test/dep\";"),
            "{d_ts}"
        );
        assert!(
            !d_ts.contains("Secret"),
            "private accessor leaked Secret: {d_ts}"
        );
        assert!(d_ts.contains("#private;"), "{d_ts}");

        for rendered in [&docs, &d_ts] {
            for expected in [
                "Total instances.",
                "static get count(): number;",
                "static set count(v: number);",
                "static set cfg(cfg: number);",
                "static get label(): string;",
                "static set label(n: number);",
                "static set onlySet(arg0: boolean);",
                "static set pair(arg0: number);",
                "protected static get prot(): number;",
                "protected static set prot(v: number);",
                "static get size(): External;",
                "static get \"weird key\"(): number;",
            ] {
                assert!(
                    rendered.contains(expected),
                    "missing `{expected}` in:\n{rendered}"
                );
            }
            assert!(!rendered.contains("hidden"), "{rendered}");
            assert!(!rendered.contains("#brand"), "{rendered}");
            assert!(!rendered.contains("#pattern_p_0"), "{rendered}");
            // Getter always renders before setter even when setter appeared first in the Vec.
            let get_pos = rendered.find("static get count(): number;").unwrap();
            let set_pos = rendered.find("static set count(v: number);").unwrap();
            assert!(get_pos < set_pos, "{rendered}");
        }

        // Single-member lookup and member listing see public/protected static accessors only.
        let members = type_member_names(&defs.types, "Box");
        for expected in ["count", "label", "onlySet", "prot", "size", "weird key"] {
            assert!(members.contains(&expected.to_string()), "{members:?}");
        }
        assert!(!members.contains(&"hidden".to_string()), "{members:?}");
        assert!(!members.contains(&"#brand".to_string()), "{members:?}");

        let box_kind = &defs.types["Box"].kind;
        let count_doc = render_class_member("Box", box_kind, "COUNT").unwrap();
        assert!(
            count_doc.contains("static get count(): number;"),
            "{count_doc}"
        );
        assert!(
            count_doc.contains("static set count(v: number);"),
            "{count_doc}"
        );
        assert!(render_class_member("Box", box_kind, "hidden").is_none());
        assert!(render_class_member("Box", box_kind, "#brand").is_none());
    }

    #[test]
    fn type_only_function_and_variable_render_with_export_type() {
        use crate::{
            FileId, GenericParameters, MethodOverload, Package, Param, Span, TypeKind, TypeSymbol,
            ValueKind, ValueSymbol, mangle,
        };

        let span = Span::at(FileId(0));
        let function = |overloads| ValueKind::Function {
            overloads,
            generics: GenericParameters::default(),
            params: Vec::new(),
            ret: Type::Number,
            type_predicate: None,
            doc: None,
        };
        let by_text = MethodOverload {
            generics: GenericParameters::default(),
            params: vec![Param::new("text", Type::String)],
            ret: Type::String,
            predicate: None,
        };
        let constant = ValueKind::Const {
            ty: Type::Number,
            doc: None,
        };
        let variable = ValueKind::Let {
            ty: Type::Number,
            doc: None,
        };
        let mut defs = PackageDeclaration::with_package("@test/typeonly");
        for (name, kind, type_only) in [
            ("f", function(vec![by_text]), true),
            ("limit", constant.clone(), true),
            ("count", variable, true),
            ("default", function(Vec::new()), true),
            ("both", function(Vec::new()), true),
            ("live", function(Vec::new()), false),
            ("delete", constant, false),
        ] {
            defs.values.insert(
                name.into(),
                ValueSymbol {
                    name: name.into(),
                    mangled_name: mangle::package_symbol("@test/typeonly", name),
                    declaration_span: span,
                    kind,
                    type_only,
                },
            );
        }
        // One `export type { both }` exports the function and the type.
        defs.types.insert(
            "both".into(),
            TypeSymbol {
                name: "both".into(),
                mangled_name: mangle::package_symbol("@test/typeonly", "both"),
                declaration_span: span,
                kind: TypeKind::Alias {
                    generics: GenericParameters::default(),
                    ty: Type::String,
                    doc: None,
                },
                type_only: true,
            },
        );

        // tsc accepts this module, and reports TS1362 for a use of `f`,
        // `limit`, `count`, `default` or `both` as a value.
        assert_eq!(
            render_packages_d_ts(&[&defs], &[]),
            r#"declare module "@test/typeonly" {
  function both(): number;
  export type { both };

  let count: number;
  export type { count };

  function default_(): number;
  export type { default_ as default };

  const delete_: number;
  export { delete_ as delete };

  function f(): number;
  function f(text: string): string;
  export type { f };

  const limit: number;
  export type { limit };

  export function live(): number;

  export type both = string;

}"#
        );

        // `live` borrows `@test/other`'s `f` and `Free`. The type-only `f` of this
        // package moves to a local name, or it would export the borrowed `f` too.
        let mut other = PackageDeclaration::with_package("@test/other");
        let borrowed = |name: &str| {
            Type::alias_ty(
                Package("@test/other".into()),
                name,
                mangle::package_symbol("@test/other", name),
                Vec::new(),
                Box::new(Type::String),
            )
        };
        for name in ["f", "Free"] {
            other.types.insert(
                name.into(),
                TypeSymbol {
                    name: name.into(),
                    mangled_name: mangle::package_symbol("@test/other", name),
                    declaration_span: span,
                    kind: TypeKind::Alias {
                        generics: GenericParameters::default(),
                        ty: Type::String,
                        doc: None,
                    },
                    type_only: false,
                },
            );
        }
        let mut borrower = defs.clone();
        let ValueKind::Function { params, ret, .. } =
            &mut borrower.values.get_mut("live").unwrap().kind
        else {
            panic!("`live` is a function");
        };
        params.push(Param::new("free", borrowed("Free")));
        *ret = borrowed("f");
        let d_ts = render_packages_d_ts(&[&borrower], &[&other]);
        assert!(
            d_ts.contains("  import type { f } from \"@test/other\";\n"),
            "{d_ts}"
        );
        assert!(
            d_ts.contains(
                "  function f_(): number;\n  function f_(text: string): string;\n  export type { f_ as f };\n"
            ),
            "{d_ts}"
        );
        assert!(
            d_ts.contains("  export function live(free: Free): f;\n"),
            "{d_ts}"
        );
        assert!(d_ts.contains("  export type { limit };\n"), "{d_ts}");

        assert_eq!(
            render_declarations(&defs),
            "function both(): number;

export type { both };

let count: number;

export type { count };

function default(): number;

export type { default };

const delete: number;

function f(): number;

function f(text: string): string;

export type { f };

const limit: number;

export type { limit };

function live(): number;

type both = string;"
        );
    }

    #[test]
    fn type_only_class_and_enum_render_with_export_type() {
        use crate::{
            ClassExtends, Dispatch, FieldSig, FileId, GenericParameters, NamespaceSymbol, Package,
            Param, Span, TypeKind, TypeSymbol, ValueKind, ValueSymbol, Visibility, mangle,
        };

        let span = Span::at(FileId(0));
        let mut defs = PackageDeclaration::with_package("@test/typeonly");
        let base_mangled = mangle::package_symbol("@test/typeonly", "Base");
        defs.types.insert(
            "Base".into(),
            TypeSymbol {
                name: "Base".into(),
                mangled_name: base_mangled.clone(),
                declaration_span: span,
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: GenericParameters::unconstrained(vec!["T".into()]),
                    fields: BTreeMap::from([(
                        "value".into(),
                        FieldSig {
                            ty: Type::TypeVar("T".into()),
                            visibility: Visibility::Public,
                            readonly: false,
                            optional: false,
                            method: false,
                            over_prototype: false,
                            abstract_property: false,
                            private_name: false,
                            inherited_from: None,
                            doc: None,
                        },
                    )]),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::new(),
                    method_visibility: BTreeMap::new(),
                    accessors: Vec::new(),
                    constructor: vec![Param::new("value", Type::TypeVar("T".into()))],
                    constructor_visibility: Visibility::Public,
                    statics: BTreeMap::new(),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::from([(
                        "tag".into(),
                        FieldSig {
                            ty: Type::String,
                            visibility: Visibility::Public,
                            readonly: true,
                            optional: false,
                            method: false,
                            over_prototype: false,
                            abstract_property: false,
                            private_name: false,
                            inherited_from: None,
                            doc: None,
                        },
                    )]),
                    static_accessors: Vec::new(),
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: true,
            },
        );
        defs.types.insert(
            "Sub".into(),
            TypeSymbol {
                name: "Sub".into(),
                mangled_name: mangle::package_symbol("@test/typeonly", "Sub"),
                declaration_span: span,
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
                    statics: BTreeMap::new(),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::new(),
                    static_accessors: Vec::new(),
                    extends: Some(ClassExtends {
                        parent: base_mangled.clone(),
                        args: vec![Type::Number],
                    }),
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: false,
            },
        );
        defs.types.insert(
            "Mode".into(),
            TypeSymbol {
                name: "Mode".into(),
                mangled_name: mangle::package_symbol("@test/typeonly", "Mode"),
                declaration_span: span,
                kind: TypeKind::NumberEnum {
                    variants: vec![("Fast".into(), 0.0), ("Safe".into(), 1.0)],
                    doc: None,
                },
                type_only: true,
            },
        );
        defs.types.insert(
            "Tag".into(),
            TypeSymbol {
                name: "Tag".into(),
                mangled_name: mangle::package_symbol("@test/typeonly", "Tag"),
                declaration_span: span,
                kind: TypeKind::StringEnum {
                    variants: vec![("Ok".into(), "ok".into())],
                    doc: None,
                },
                type_only: true,
            },
        );
        defs.types.insert(
            "LiveEnum".into(),
            TypeSymbol {
                name: "LiveEnum".into(),
                mangled_name: mangle::package_symbol("@test/typeonly", "LiveEnum"),
                declaration_span: span,
                kind: TypeKind::NumberEnum {
                    variants: vec![("A".into(), 0.0)],
                    doc: None,
                },
                type_only: false,
            },
        );
        // `type_only: true` on an interface or alias does not add a redundant `export type { ... }`.
        defs.types.insert(
            "Shape".into(),
            TypeSymbol {
                name: "Shape".into(),
                mangled_name: mangle::package_symbol("@test/typeonly", "Shape"),
                declaration_span: span,
                kind: TypeKind::Interface {
                    extends: Vec::new(),
                    generics: GenericParameters::default(),
                    methods: BTreeMap::new(),
                    call: None,
                    construct: None,
                    properties: BTreeMap::new(),
                    index: None,
                    more_indexes: Vec::new(),
                    dispatch: Dispatch::VTable,
                    doc: None,
                },
                type_only: true,
            },
        );
        defs.types.insert(
            "Alias".into(),
            TypeSymbol {
                name: "Alias".into(),
                mangled_name: mangle::package_symbol("@test/typeonly", "Alias"),
                declaration_span: span,
                kind: TypeKind::Alias {
                    generics: GenericParameters::default(),
                    ty: Type::String,
                    doc: None,
                },
                type_only: true,
            },
        );
        // Reserved-word type-only export with a colliding `default_` value in scope.
        defs.values.insert(
            "default_".into(),
            ValueSymbol {
                name: "default_".into(),
                mangled_name: mangle::package_symbol("@test/typeonly", "default_"),
                declaration_span: span,
                kind: ValueKind::Const {
                    ty: Type::Number,
                    doc: None,
                },
                type_only: false,
            },
        );
        defs.types.insert(
            "default".into(),
            TypeSymbol {
                name: "default".into(),
                mangled_name: mangle::package_symbol("@test/typeonly", "default"),
                declaration_span: span,
                kind: TypeKind::NumberEnum {
                    variants: vec![("Only".into(), 1.0)],
                    doc: None,
                },
                type_only: true,
            },
        );
        // Namespace-nested types never emit `export type { ... }`.
        let mut ns = NamespaceSymbol {
            name: "Ns".into(),
            mangled_prefix: mangle::package_symbol("@test/typeonly", "Ns"),
            declaration_span: span,
            values: BTreeMap::new(),
            types: BTreeMap::new(),
            namespaces: BTreeMap::new(),
            doc: None,
        };
        ns.types.insert(
            "Inner".into(),
            TypeSymbol {
                name: "Inner".into(),
                mangled_name: mangle::package_symbol("@test/typeonly", "Ns.Inner"),
                declaration_span: span,
                kind: TypeKind::NumberEnum {
                    variants: vec![("X".into(), 0.0)],
                    doc: None,
                },
                type_only: true,
            },
        );
        defs.namespaces.insert("Ns".into(), ns);

        let mut consumer = PackageDeclaration::with_package("@test/consumer");
        consumer.values.insert(
            "Base".into(),
            ValueSymbol {
                name: "Base".into(),
                mangled_name: mangle::package_symbol("@test/consumer", "Base"),
                declaration_span: span,
                kind: ValueKind::Const {
                    ty: Type::Number,
                    doc: None,
                },
                type_only: false,
            },
        );
        consumer.values.insert(
            "useBase".into(),
            ValueSymbol {
                name: "useBase".into(),
                mangled_name: mangle::package_symbol("@test/consumer", "useBase"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: vec![Param::new(
                        "b",
                        Type::ClassRef {
                            package: Package("@test/typeonly".into()),
                            name: "Base".into(),
                            mangled: base_mangled,
                            args: vec![Type::String],
                        },
                    )],
                    ret: Type::Void,
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );

        let d_ts = render_packages_d_ts(&[&defs, &consumer], &[]);
        assert!(
            d_ts.contains("  class Base<T> {\n"),
            "type-only class should not carry export keyword: {d_ts}"
        );
        assert!(!d_ts.contains("export class Base"), "{d_ts}");
        assert!(d_ts.contains("  }\n  export type { Base };\n"), "{d_ts}");
        assert!(
            d_ts.contains("  export class Sub extends Base<number> {\n"),
            "regular class stays exported and can extend same-module Base: {d_ts}"
        );
        assert!(!d_ts.contains("export type { Sub }"), "{d_ts}");
        assert!(
            d_ts.contains(
                "  enum Mode {\n    Fast = 0,\n    Safe = 1,\n  }\n  export type { Mode };\n"
            ),
            "{d_ts}"
        );
        assert!(!d_ts.contains("export enum Mode"), "{d_ts}");
        assert!(
            d_ts.contains("  enum Tag {\n    Ok = \"ok\",\n  }\n  export type { Tag };\n"),
            "{d_ts}"
        );
        assert!(!d_ts.contains("export enum Tag"), "{d_ts}");
        assert!(d_ts.contains("  export enum LiveEnum {\n"), "{d_ts}");
        assert!(!d_ts.contains("export type { LiveEnum }"), "{d_ts}");
        assert!(d_ts.contains("  export interface Shape {\n"), "{d_ts}");
        assert!(!d_ts.contains("export type { Shape }"), "{d_ts}");
        assert!(d_ts.contains("  export type Alias = string;\n"), "{d_ts}");
        assert!(!d_ts.contains("export type { Alias }"), "{d_ts}");
        assert!(
            d_ts.contains(
                "  enum default_1 {\n    Only = 1,\n  }\n  export type { default_1 as default };\n"
            ),
            "reserved-word type-only export should pick a collision-free local name: {d_ts}"
        );
        assert!(!d_ts.contains("export type { Inner }"), "{d_ts}");
        // Consumer declaring `const Base` must not emit conflicting `import type { Base }`.
        assert!(
            !d_ts.contains("import type { Base } from \"@test/typeonly\";"),
            "class import conflicts with local value even when type-only: {d_ts}"
        );

        let docs = render_declarations(&defs);
        assert!(docs.contains("class Base<T> {\n"), "{docs}");
        assert!(docs.contains("}\nexport type { Base };\n"), "{docs}");
        assert!(
            docs.contains("enum Mode {\n  Fast = 0,\n  Safe = 1,\n}\nexport type { Mode };\n"),
            "{docs}"
        );
        assert!(
            docs.contains("enum Tag {\n  Ok = \"ok\",\n}\nexport type { Tag };\n"),
            "{docs}"
        );
        assert!(!docs.contains("export type { Sub }"), "{docs}");
        assert!(!docs.contains("export type { LiveEnum }"), "{docs}");
        assert!(!docs.contains("export type { Shape }"), "{docs}");
        assert!(!docs.contains("export type { Alias }"), "{docs}");

        let selected = render_selected_declarations(&defs);
        assert!(selected.contains("export type { Base };"), "{selected}");
        assert!(selected.contains("export type { Mode };"), "{selected}");
        assert!(selected.contains("export type { Tag };"), "{selected}");
        assert!(!selected.contains("export type { Inner }"), "{selected}");
    }

    #[test]
    fn type_only_local_names_preserve_contextual_keywords_and_rewrite_references() {
        use crate::{
            ClassExtends, FileId, GenericParameters, MethodSig, Package, Param, Span, TypeKind,
            TypeSymbol, ValueKind, ValueSymbol, Visibility, mangle,
            types::{EnumMember, LiteralF64},
        };

        let span = Span::at(FileId(0));

        // 1. Contextual keyword (`get`) is legal on `class`/`enum` and stays unrenamed.
        let mut contextual = PackageDeclaration::with_package("@test/contextual");
        let get_mangled = mangle::package_symbol("@test/contextual", "get");
        let get_ref = Type::ClassRef {
            package: Package("@test/contextual".into()),
            name: "get".into(),
            mangled: get_mangled.clone(),
            args: Vec::new(),
        };
        contextual.types.insert(
            "get".into(),
            TypeSymbol {
                name: "get".into(),
                mangled_name: get_mangled,
                declaration_span: span,
                kind: TypeKind::Class {
                    abstract_class: false,
                    generics: GenericParameters::default(),
                    fields: BTreeMap::new(),
                    narrowing_checks: BTreeMap::new(),
                    methods: BTreeMap::from([(
                        "next".into(),
                        MethodSig {
                            overloads: Vec::new(),
                            optional: false,
                            generics: GenericParameters::default(),
                            params: Vec::new(),
                            ret: get_ref.clone(),
                            predicate: None,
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
                type_only: true,
            },
        );
        contextual.values.insert(
            "make".into(),
            ValueSymbol {
                name: "make".into(),
                mangled_name: mangle::package_symbol("@test/contextual", "make"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: Vec::new(),
                    ret: get_ref,
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        let contextual_dts = render_packages_d_ts(&[&contextual], &[]);
        assert!(
            contextual_dts.contains("  export function make(): get;\n"),
            "{contextual_dts}"
        );
        assert!(
            contextual_dts.contains("  class get {\n"),
            "{contextual_dts}"
        );
        assert!(
            contextual_dts.contains("    next(): get;\n"),
            "{contextual_dts}"
        );
        assert!(
            contextual_dts.contains("  }\n  export type { get };\n"),
            "{contextual_dts}"
        );

        // 2. Disallowed names (`default`, `string`) rewrite same-module references,
        //    enum-member references, and same-module `extends` while avoiding
        //    imported parent bindings (`default_`, `default_1`) and preserving
        //    primitive `string`.
        let mut other = PackageDeclaration::with_package("@test/other");
        let other_default_mangled = mangle::package_symbol("@test/other", "default_");
        other.types.insert(
            "default_".into(),
            class_symbol("@test/other", "default_", None),
        );

        let mut pkg = PackageDeclaration::with_package("@test/disallowed");
        let base_mangled = mangle::package_symbol("@test/disallowed::./internal", "Base");
        let str_class_mangled = mangle::package_symbol("@test/disallowed::./internal", "Text");
        let enum_mangled = mangle::package_symbol("@test/disallowed::./internal", "Kind");
        pkg.values.insert(
            "default_".into(),
            ValueSymbol {
                name: "default_".into(),
                mangled_name: mangle::package_symbol("@test/disallowed", "default_"),
                declaration_span: span,
                kind: ValueKind::Const {
                    ty: Type::Number,
                    doc: None,
                },
                type_only: false,
            },
        );
        pkg.types.insert(
            "OtherSub".into(),
            class_symbol(
                "@test/disallowed",
                "OtherSub",
                Some(ClassExtends::plain(other_default_mangled)),
            ),
        );
        pkg.types.insert(
            "default".into(),
            TypeSymbol {
                name: "default".into(),
                mangled_name: base_mangled.clone(),
                declaration_span: span,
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
                    statics: BTreeMap::new(),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::new(),
                    static_accessors: Vec::new(),
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: true,
            },
        );
        pkg.types.insert(
            "Sub".into(),
            class_symbol(
                "@test/disallowed",
                "Sub",
                Some(ClassExtends::plain(base_mangled.clone())),
            ),
        );
        pkg.types.insert(
            "string".into(),
            TypeSymbol {
                name: "string".into(),
                mangled_name: str_class_mangled.clone(),
                declaration_span: span,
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
                    statics: BTreeMap::new(),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::new(),
                    static_accessors: Vec::new(),
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: true,
            },
        );
        pkg.types.insert(
            "delete".into(),
            TypeSymbol {
                name: "delete".into(),
                mangled_name: enum_mangled.clone(),
                declaration_span: span,
                kind: TypeKind::NumberEnum {
                    variants: vec![("Only".into(), 1.0)],
                    doc: None,
                },
                type_only: true,
            },
        );
        pkg.values.insert(
            "makeBase".into(),
            ValueSymbol {
                name: "makeBase".into(),
                mangled_name: mangle::package_symbol("@test/disallowed", "makeBase"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: Vec::new(),
                    ret: Type::ClassRef {
                        package: Package("@test/disallowed".into()),
                        name: "Base".into(),
                        mangled: base_mangled,
                        args: Vec::new(),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        pkg.values.insert(
            "wrapText".into(),
            ValueSymbol {
                name: "wrapText".into(),
                mangled_name: mangle::package_symbol("@test/disallowed", "wrapText"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: vec![Param::new("s", Type::String)],
                    ret: Type::ClassRef {
                        package: Package("@test/disallowed".into()),
                        name: "Text".into(),
                        mangled: str_class_mangled,
                        args: Vec::new(),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        pkg.values.insert(
            "onlyMember".into(),
            ValueSymbol {
                name: "onlyMember".into(),
                mangled_name: mangle::package_symbol("@test/disallowed", "onlyMember"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: Vec::new(),
                    ret: Type::NumberEnum {
                        mangled: enum_mangled,
                        package: Package("@test/disallowed".into()),
                        name: "Kind".into(),
                        member: Some(EnumMember {
                            name: "Only".into(),
                            value: LiteralF64(1.0),
                            member_count: 1,
                        }),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );

        let renamed = with_public_type_names(&pkg);
        assert!(
            renamed.types["default"].type_only,
            "with_public_type_names must preserve type_only"
        );

        let d_ts = render_packages_d_ts(&[&pkg], &[&other]);
        // `default_` is taken by the local const and `default_1` by the imported
        // parent from `@test/other`, so the type-only `default` class picks `default_2`.
        assert!(
            d_ts.contains("  import type { default_ as default_1 } from \"@test/other\";\n"),
            "{d_ts}"
        );
        assert!(
            d_ts.contains("  export function makeBase(): default_2;\n"),
            "{d_ts}"
        );
        assert!(d_ts.contains("  class default_2 {\n"), "{d_ts}");
        assert!(
            d_ts.contains("  export type { default_2 as default };\n"),
            "{d_ts}"
        );
        assert!(
            d_ts.contains("  export class Sub extends default_2 {\n"),
            "{d_ts}"
        );
        assert!(
            d_ts.contains("  export class OtherSub extends default_1 {\n"),
            "{d_ts}"
        );
        assert!(
            d_ts.contains("  export function wrapText(s: string): string_;\n"),
            "primitive `string` stays `string` while the class ref rewrites to `string_`: {d_ts}"
        );
        assert!(d_ts.contains("  class string_ {\n"), "{d_ts}");
        assert!(
            d_ts.contains("  export type { string_ as string };\n"),
            "{d_ts}"
        );
        assert!(
            d_ts.contains("  export function onlyMember(): delete_.Only;\n"),
            "{d_ts}"
        );
        assert!(
            d_ts.contains(
                "  enum delete_ {\n    Only = 1,\n  }\n  export type { delete_ as delete };\n"
            ),
            "{d_ts}"
        );

        // 3. A module whose ONLY export is a `type_only` class renders without any
        //    other `export` keyword.
        let mut only = PackageDeclaration::with_package("@test/only");
        let mut lone = class_symbol("@test/only", "Lone", None);
        lone.type_only = true;
        only.types.insert("Lone".into(), lone);
        let only_dts = render_packages_d_ts(&[&only], &[]);
        assert_eq!(
            only_dts,
            "declare module \"@test/only\" {\n  class Lone {\n    constructor();\n  }\n  export type { Lone };\n\n}"
        );

        // 4. Dual value + disallowed `type_only` export (`export class Base` +
        //    `export type { Base as default }`) keeps one nominal class declaration
        //    and lets consumers import `Base` rather than `default`.
        let mut dual = PackageDeclaration::with_package("@test/dual");
        let dual_mangled = mangle::package_symbol("@test/dual", "Base");
        let mut base_cls = class_symbol("@test/dual", "Base", None);
        if let TypeKind::Class { fields, .. } = &mut base_cls.kind {
            fields.insert(
                "#secret".into(),
                crate::FieldSig {
                    ty: Type::Number,
                    visibility: Visibility::Private,
                    readonly: false,
                    optional: false,
                    method: false,
                    over_prototype: false,
                    abstract_property: false,
                    private_name: true,
                    inherited_from: None,
                    doc: None,
                },
            );
        }
        dual.types.insert("Base".into(), base_cls.clone());
        dual.types.insert(
            "default".into(),
            TypeSymbol {
                name: "default".into(),
                type_only: true,
                ..base_cls
            },
        );
        dual.types.insert(
            "Sub".into(),
            class_symbol(
                "@test/dual",
                "Sub",
                Some(ClassExtends::plain(dual_mangled.clone())),
            ),
        );
        dual.values.insert(
            "make".into(),
            ValueSymbol {
                name: "make".into(),
                mangled_name: mangle::package_symbol("@test/dual", "make"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: Vec::new(),
                    ret: Type::ClassRef {
                        package: Package("@test/dual".into()),
                        name: "Base".into(),
                        mangled: dual_mangled.clone(),
                        args: Vec::new(),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        let mut dual_consumer = PackageDeclaration::with_package("@test/dual-consumer");
        dual_consumer.types.insert(
            "Child".into(),
            class_symbol(
                "@test/dual-consumer",
                "Child",
                Some(ClassExtends::plain(dual_mangled)),
            ),
        );
        let dual_dts = render_packages_d_ts(&[&dual, &dual_consumer], &[]);
        assert!(
            dual_dts.contains("  export function make(): Base;\n"),
            "{dual_dts}"
        );
        assert!(
            dual_dts.contains("  export class Base {\n    #private;\n"),
            "{dual_dts}"
        );
        assert!(
            dual_dts.contains("  export type { Base as default };\n"),
            "{dual_dts}"
        );
        assert!(
            !dual_dts.contains("class default_"),
            "must not emit a second class: {dual_dts}"
        );
        assert!(
            dual_dts.contains("  export class Sub extends Base {\n"),
            "{dual_dts}"
        );
        assert!(
            dual_dts.contains("  import type { Base } from \"@test/dual\";\n"),
            "consumer must import Base, not default: {dual_dts}"
        );
        assert!(
            dual_dts.contains("  export class Child extends Base {\n"),
            "{dual_dts}"
        );

        // 5. Two disallowed `type_only` exports for one class emit a single class
        //    declaration plus both `export type` clauses, and consumers importing
        //    under an explicit alias vs an inferred disallowed name both render
        //    valid TypeScript.
        let mut two_disallowed = PackageDeclaration::with_package("@test/two");
        let two_mangled = mangle::package_symbol("@test/two::./inner", "Hidden");
        let mut hidden_cls = class_symbol("@test/two", "default", None);
        hidden_cls.mangled_name = two_mangled.clone();
        hidden_cls.type_only = true;
        two_disallowed
            .types
            .insert("default".into(), hidden_cls.clone());
        two_disallowed.types.insert(
            "string".into(),
            TypeSymbol {
                name: "string".into(),
                ..hidden_cls
            },
        );
        two_disallowed.types.insert(
            "Sub".into(),
            class_symbol(
                "@test/two",
                "Sub",
                Some(ClassExtends::plain(two_mangled.clone())),
            ),
        );
        two_disallowed.values.insert(
            "make".into(),
            ValueSymbol {
                name: "make".into(),
                mangled_name: mangle::package_symbol("@test/two", "make"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: Vec::new(),
                    ret: Type::ClassRef {
                        package: Package("@test/two".into()),
                        name: "Hidden".into(),
                        mangled: two_mangled.clone(),
                        args: Vec::new(),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        let mut two_consumer = PackageDeclaration::with_package("@test/two-consumer");
        two_consumer.values.insert(
            "aliased".into(),
            ValueSymbol {
                name: "aliased".into(),
                mangled_name: mangle::package_symbol("@test/two-consumer", "aliased"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: Vec::new(),
                    ret: Type::ClassRef {
                        package: Package("@test/two".into()),
                        name: "S".into(),
                        mangled: two_mangled.clone(),
                        args: Vec::new(),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        let mut inferred_consumer = PackageDeclaration::with_package("@test/inferred-consumer");
        inferred_consumer.values.insert(
            "inferred".into(),
            ValueSymbol {
                name: "inferred".into(),
                mangled_name: mangle::package_symbol("@test/inferred-consumer", "inferred"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: vec![Param::new("label", Type::String)],
                    ret: Type::ClassRef {
                        package: Package("@test/two".into()),
                        name: "string".into(),
                        mangled: two_mangled,
                        args: Vec::new(),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        let two_dts =
            render_packages_d_ts(&[&two_disallowed, &two_consumer, &inferred_consumer], &[]);
        assert!(
            two_dts.contains("  export function make(): default_;\n"),
            "{two_dts}"
        );
        assert!(two_dts.contains("  class default_ {\n"), "{two_dts}");
        assert!(
            two_dts.contains("  export type { default_ as default };\n"),
            "{two_dts}"
        );
        assert!(
            two_dts.contains("  export type { default_ as string };\n"),
            "{two_dts}"
        );
        assert!(
            !two_dts.contains("class string_"),
            "must not emit a second class: {two_dts}"
        );
        assert!(
            two_dts.contains("  export class Sub extends default_ {\n"),
            "{two_dts}"
        );
        assert!(
            two_dts.contains("  import type { default as S } from \"@test/two\";\n"),
            "{two_dts}"
        );
        assert!(
            two_dts.contains("  import type { default as default_ } from \"@test/two\";\n"),
            "foreign disallowed reference must be aliased: {two_dts}"
        );
        assert!(
            two_dts.contains("  export function inferred(label: string): default_;\n"),
            "primitive string stays string while foreign disallowed ref rewrites: {two_dts}"
        );

        // 6. Type/clause keywords (`infer`, `keyof`, `readonly`, `unique`,
        //    `implements`, `await`) are renamed locally so references and `extends`
        //    remain valid TypeScript.
        for kw in [
            "infer",
            "keyof",
            "readonly",
            "unique",
            "implements",
            "await",
        ] {
            let mut kw_pkg = PackageDeclaration::with_package("@test/kw");
            let kw_mangled = mangle::package_symbol("@test/kw", kw);
            let mut kw_cls = class_symbol("@test/kw", kw, None);
            kw_cls.type_only = true;
            kw_pkg.types.insert(kw.into(), kw_cls);
            kw_pkg.types.insert(
                "Child".into(),
                class_symbol(
                    "@test/kw",
                    "Child",
                    Some(ClassExtends::plain(kw_mangled.clone())),
                ),
            );
            kw_pkg.values.insert(
                "make".into(),
                ValueSymbol {
                    name: "make".into(),
                    mangled_name: mangle::package_symbol("@test/kw", "make"),
                    declaration_span: span,
                    kind: ValueKind::Function {
                        overloads: Vec::new(),
                        generics: GenericParameters::default(),
                        params: Vec::new(),
                        ret: Type::ClassRef {
                            package: Package("@test/kw".into()),
                            name: kw.into(),
                            mangled: kw_mangled,
                            args: Vec::new(),
                        },
                        type_predicate: None,
                        doc: None,
                    },
                    type_only: false,
                },
            );
            let kw_dts = render_packages_d_ts(&[&kw_pkg], &[]);
            assert!(
                kw_dts.contains(&format!("  class {kw}_ {{\n")),
                "keyword `{kw}` should be renamed locally: {kw_dts}"
            );
            assert!(
                kw_dts.contains(&format!("  export type {{ {kw}_ as {kw} }};\n")),
                "{kw_dts}"
            );
            assert!(
                kw_dts.contains(&format!("  export function make(): {kw}_;\n")),
                "{kw_dts}"
            );
            assert!(
                kw_dts.contains(&format!("  export class Child extends {kw}_ {{\n")),
                "{kw_dts}"
            );
        }

        // 7. Cross-package re-exports of a disallowed `type_only` class never
        //    create cyclic self-imports or split `#private` nominal identity.
        let mut orig = PackageDeclaration::with_package("@test/orig");
        let orig_mangled = mangle::package_symbol("@test/orig", "Base");
        let mut orig_base = class_symbol("@test/orig", "default", None);
        orig_base.mangled_name = orig_mangled.clone();
        orig_base.type_only = true;
        orig.types.insert("default".into(), orig_base.clone());
        orig.types.insert(
            "Sub".into(),
            class_symbol(
                "@test/orig",
                "Sub",
                Some(ClassExtends::plain(orig_mangled.clone())),
            ),
        );
        orig.values.insert(
            "make".into(),
            ValueSymbol {
                name: "make".into(),
                mangled_name: mangle::package_symbol("@test/orig", "make"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: Vec::new(),
                    ret: Type::ClassRef {
                        package: Package("@test/orig".into()),
                        name: "Base".into(),
                        mangled: orig_mangled.clone(),
                        args: Vec::new(),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        let mut reexporter = PackageDeclaration::with_package("@test/reexporter");
        reexporter.types.insert(
            "Base".into(),
            TypeSymbol {
                name: "Base".into(),
                ..orig_base
            },
        );
        let reexport_dts = render_packages_d_ts(&[&orig, &reexporter], &[]);
        assert!(
            !reexport_dts.contains("import type { Base } from \"@test/reexporter\""),
            "origin module must not import its own type back from a re-exporter: {reexport_dts}"
        );
        assert!(
            reexport_dts.contains("  export function make(): default_;\n"),
            "{reexport_dts}"
        );
        assert!(
            reexport_dts.contains("  export class Sub extends default_ {\n"),
            "{reexport_dts}"
        );

        // 8. Foreign disallowed reference + reserved-word value export (`default`)
        //    avoids `render_ts_value`'s `default_` alias, and a local `type_only`
        //    class named `default_` also renames around it.
        let mut res_val_consumer = PackageDeclaration::with_package("@test/res-val");
        res_val_consumer.values.insert(
            "default".into(),
            ValueSymbol {
                name: "default".into(),
                mangled_name: mangle::package_symbol("@test/res-val", "default"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: Vec::new(),
                    ret: Type::ClassRef {
                        package: Package("@test/orig".into()),
                        name: "default".into(),
                        mangled: orig_mangled,
                        args: Vec::new(),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        let mut colliding_local = class_symbol("@test/res-val", "default_", None);
        colliding_local.type_only = true;
        res_val_consumer
            .types
            .insert("default_".into(), colliding_local);
        let res_val_dts = render_packages_d_ts(&[&res_val_consumer], &[&orig]);
        assert!(
            res_val_dts.contains("  import type { default as default_1 } from \"@test/orig\";\n"),
            "must avoid `default_` synthesized by `render_ts_value`: {res_val_dts}"
        );
        assert!(
            res_val_dts
                .contains("  function default_(): default_1;\n  export { default_ as default };\n"),
            "{res_val_dts}"
        );
        assert!(
            res_val_dts.contains("  class default__ {\n"),
            "local type-only class named `default_` must avoid `render_ts_value`'s `default_`: {res_val_dts}"
        );
        assert!(
            res_val_dts.contains("  export type { default__ as default_ };\n"),
            "{res_val_dts}"
        );

        // 9. Pass ordering: a foreign disallowed reference whose exported name is
        //    `Foo` must not steal `Foo` from a later ordinary reference to a
        //    different module's `Foo`.
        let mut mod_a = PackageDeclaration::with_package("@test/mod-a");
        let mod_a_foo = mangle::package_symbol("@test/mod-a", "Foo");
        mod_a
            .types
            .insert("Foo".into(), class_symbol("@test/mod-a", "Foo", None));
        let mut mod_b = PackageDeclaration::with_package("@test/mod-b");
        let mod_b_foo = mangle::package_symbol("@test/mod-b", "Foo");
        mod_b
            .types
            .insert("Foo".into(), class_symbol("@test/mod-b", "Foo", None));
        let mut order_consumer = PackageDeclaration::with_package("@test/order");
        order_consumer.values.insert(
            "a_disallowed".into(),
            ValueSymbol {
                name: "a_disallowed".into(),
                mangled_name: mangle::package_symbol("@test/order", "a_disallowed"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: Vec::new(),
                    ret: Type::ClassRef {
                        package: Package("@test/mod-b".into()),
                        name: "default".into(),
                        mangled: mod_b_foo,
                        args: Vec::new(),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        order_consumer.values.insert(
            "z_ordinary".into(),
            ValueSymbol {
                name: "z_ordinary".into(),
                mangled_name: mangle::package_symbol("@test/order", "z_ordinary"),
                declaration_span: span,
                kind: ValueKind::Function {
                    overloads: Vec::new(),
                    generics: GenericParameters::default(),
                    params: Vec::new(),
                    ret: Type::ClassRef {
                        package: Package("@test/mod-a".into()),
                        name: "Foo".into(),
                        mangled: mod_a_foo,
                        args: Vec::new(),
                    },
                    type_predicate: None,
                    doc: None,
                },
                type_only: false,
            },
        );
        let order_dts = render_packages_d_ts(&[&order_consumer], &[&mod_a, &mod_b]);
        assert!(
            order_dts.contains("  import type { Foo } from \"@test/mod-a\";\n"),
            "{order_dts}"
        );
        assert!(
            order_dts.contains("  import type { Foo as Foo1 } from \"@test/mod-b\";\n"),
            "{order_dts}"
        );
        assert!(
            order_dts.contains("  export function a_disallowed(): Foo1;\n"),
            "{order_dts}"
        );
        assert!(
            order_dts.contains("  export function z_ordinary(): Foo;\n"),
            "{order_dts}"
        );

        // Type-only class with static accessors referencing a foreign type, a foreign
        // disallowed name, and a same-module renamed type-only type, plus private/#private accessors.
        let mut ext = PackageDeclaration::with_package("@test/ext-sa");
        let ext_item_mangled = mangle::package_symbol("@test/ext-sa", "Item");
        let ext_default_mangled = mangle::package_symbol("@test/ext-sa", "default");
        let ext_secret_mangled = mangle::package_symbol("@test/ext-sa", "Hidden");
        for (name, mangled) in [
            ("Item", &ext_item_mangled),
            ("default", &ext_default_mangled),
            ("Hidden", &ext_secret_mangled),
        ] {
            ext.types.insert(
                name.into(),
                TypeSymbol {
                    name: name.into(),
                    mangled_name: mangled.clone(),
                    declaration_span: span,
                    kind: TypeKind::Interface {
                        extends: Vec::new(),
                        generics: GenericParameters::default(),
                        methods: BTreeMap::new(),
                        call: None,
                        construct: None,
                        properties: BTreeMap::new(),
                        index: None,
                        more_indexes: Vec::new(),
                        dispatch: crate::Dispatch::VTable,
                        doc: None,
                    },
                    type_only: false,
                },
            );
        }
        let mut sa_pkg = PackageDeclaration::with_package("@test/typeonly-sa");
        let local_default_mangled = mangle::package_symbol("@test/typeonly-sa", "LocalDefault");
        sa_pkg.types.insert(
            "default".into(),
            TypeSymbol {
                name: "default".into(),
                mangled_name: local_default_mangled.clone(),
                declaration_span: span,
                kind: TypeKind::NumberEnum {
                    variants: vec![("One".into(), 1.0)],
                    doc: None,
                },
                type_only: true,
            },
        );
        let box_mangled = mangle::package_symbol("@test/typeonly-sa", "Box");
        sa_pkg.types.insert(
            "Box".into(),
            TypeSymbol {
                name: "Box".into(),
                mangled_name: box_mangled.clone(),
                declaration_span: span,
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
                    statics: BTreeMap::new(),
                    static_visibility: BTreeMap::new(),
                    static_fields: BTreeMap::new(),
                    static_accessors: vec![
                        crate::StaticAccessorSig {
                            accessor: crate::AccessorSig::Getter {
                                name: "item".into(),
                                ret_ty: Type::InterfaceRef {
                                    package: Package("@test/ext-sa".into()),
                                    name: "Item".into(),
                                    mangled: ext_item_mangled,
                                    args: Vec::new(),
                                },
                                private_name: false,
                                abstract_member: false,
                            },
                            function: mangle::extend(
                                &mangle::static_member(&box_mangled, "item"),
                                "<get>",
                            ),
                            visibility: Visibility::Public,
                            inherited_from: None,
                            reads_this: false,
                            doc: None,
                        },
                        crate::StaticAccessorSig {
                            accessor: crate::AccessorSig::Setter {
                                name: "extDefault".into(),
                                param: Param::new(
                                    "v",
                                    Type::InterfaceRef {
                                        package: Package("@test/ext-sa".into()),
                                        name: "default".into(),
                                        mangled: ext_default_mangled,
                                        args: Vec::new(),
                                    },
                                ),
                                private_name: false,
                                abstract_member: false,
                            },
                            function: mangle::extend(
                                &mangle::static_member(&box_mangled, "extDefault"),
                                "<set>",
                            ),
                            visibility: Visibility::Protected,
                            inherited_from: None,
                            reads_this: false,
                            doc: None,
                        },
                        crate::StaticAccessorSig {
                            accessor: crate::AccessorSig::Getter {
                                name: "localDefault".into(),
                                ret_ty: Type::NumberEnum {
                                    package: Package("@test/typeonly-sa".into()),
                                    name: "default".into(),
                                    mangled: local_default_mangled,
                                    member: None,
                                },
                                private_name: false,
                                abstract_member: false,
                            },
                            function: mangle::extend(
                                &mangle::static_member(&box_mangled, "localDefault"),
                                "<get>",
                            ),
                            visibility: Visibility::Public,
                            inherited_from: None,
                            reads_this: false,
                            doc: None,
                        },
                        crate::StaticAccessorSig {
                            accessor: crate::AccessorSig::Getter {
                                name: "#brand".into(),
                                ret_ty: Type::InterfaceRef {
                                    package: Package("@test/ext-sa".into()),
                                    name: "Hidden".into(),
                                    mangled: ext_secret_mangled,
                                    args: Vec::new(),
                                },
                                private_name: true,
                                abstract_member: false,
                            },
                            function: mangle::extend(
                                &mangle::static_member(&box_mangled, "#brand"),
                                "<get>",
                            ),
                            visibility: Visibility::Private,
                            inherited_from: None,
                            reads_this: false,
                            doc: None,
                        },
                    ],
                    extends: None,
                    implements: Vec::new(),
                    doc: None,
                },
                type_only: true,
            },
        );
        let sa_dts = render_packages_d_ts(&[&sa_pkg], &[&ext]);
        assert!(
            sa_dts.contains("  import type { Item } from \"@test/ext-sa\";\n"),
            "{sa_dts}"
        );
        assert!(
            sa_dts.contains("  import type { default as default_ } from \"@test/ext-sa\";\n"),
            "{sa_dts}"
        );
        assert!(
            !sa_dts.contains("Hidden"),
            "private static accessor leaked Hidden: {sa_dts}"
        );
        assert!(sa_dts.contains("  class Box {\n"), "{sa_dts}");
        assert!(sa_dts.contains("    #private;\n"), "{sa_dts}");
        assert!(
            sa_dts.contains("    static get item(): Item;\n"),
            "{sa_dts}"
        );
        assert!(
            sa_dts.contains("    protected static set extDefault(v: default_);\n"),
            "{sa_dts}"
        );
        assert!(
            sa_dts.contains("    static get localDefault(): default_1;\n"),
            "{sa_dts}"
        );
        assert!(sa_dts.contains("  }\n  export type { Box };\n"), "{sa_dts}");
        assert!(
            sa_dts.contains("  export type { default_1 as default };\n"),
            "{sa_dts}"
        );
    }

    #[test]
    fn lib_submilli_d_ts_has_no_class_const_name_collisions() {
        let lib = render_lib_submilli_d_ts();
        // Top-level constructor-paired classes render as interfaces alongside
        // their `const` bindings, while standalone classes remain classes.
        for name in ["RegExp", "TextEncoder", "TextDecoder"] {
            assert!(
                lib.contains(&format!("declare interface {name} {{\n")),
                "expected `{name}` to render as an interface:\n{lib}"
            );
            assert!(
                lib.contains(&format!("declare const {name}: {name}Constructor;")),
                "expected `declare const {name}: {name}Constructor;`:\n{lib}"
            );
            assert!(
                !lib.contains(&format!("declare class {name}")),
                "unexpected `declare class {name}` colliding with `const {name}`:\n{lib}"
            );
        }
        for name in ["Error", "Map<K = unknown, V = unknown>", "Set<T = unknown>"] {
            assert!(
                lib.contains(&format!("declare class {name} {{\n")),
                "expected `{name}` to remain a class:\n{lib}"
            );
        }
        // Temporal namespace classes paired with `const X: Temporal.XConstructor`
        // likewise render as interfaces.
        for name in [
            "Duration",
            "Instant",
            "PlainDate",
            "PlainDateTime",
            "PlainMonthDay",
            "PlainTime",
            "PlainYearMonth",
            "ZonedDateTime",
        ] {
            assert!(
                lib.contains(&format!("  interface {name} {{\n")),
                "expected `Temporal.{name}` to render as an interface"
            );
            assert!(
                lib.contains(&format!("  const {name}: Temporal.{name}Constructor;")),
                "expected `Temporal.{name}` const binding"
            );
            assert!(
                !lib.contains(&format!("  class {name} {{")),
                "unexpected `class {name}` colliding with `const {name}` in Temporal"
            );
        }

        // General invariant: no scope in lib.submilli.d.ts or stdlib.d.ts
        // declares both a `class X` and a `const`/`let X`.
        assert_no_class_value_collisions(&lib);
        assert_no_class_value_collisions(&render_stdlib_d_ts());
    }

    fn assert_no_class_value_collisions(rendered: &str) {
        let mut scope_depth = 0usize;
        let mut classes_by_scope: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
        let mut values_by_scope: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
        for line in rendered.lines() {
            let trimmed = line.trim();
            let rest = trimmed.strip_prefix("declare ").unwrap_or(trimmed);
            let rest = rest.strip_prefix("export ").unwrap_or(rest);
            if let Some(after) = rest.strip_prefix("class ")
                && let Some(ident) = after
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .next()
                && !ident.is_empty()
            {
                classes_by_scope
                    .entry(scope_depth)
                    .or_default()
                    .insert(ident.to_string());
            } else if let Some(after) = rest
                .strip_prefix("const ")
                .or_else(|| rest.strip_prefix("let "))
                && let Some(ident) = after
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .next()
                && !ident.is_empty()
            {
                values_by_scope
                    .entry(scope_depth)
                    .or_default()
                    .insert(ident.to_string());
            }
            if trimmed.ends_with('{') {
                scope_depth += 1;
            } else if trimmed == "}" {
                classes_by_scope.remove(&scope_depth);
                values_by_scope.remove(&scope_depth);
                scope_depth = scope_depth.saturating_sub(1);
            }
            if let (Some(classes), Some(values)) = (
                classes_by_scope.get(&scope_depth),
                values_by_scope.get(&scope_depth),
            ) {
                let collisions: Vec<_> = classes.intersection(values).collect();
                assert!(
                    collisions.is_empty(),
                    "class/value name collisions at depth {scope_depth}: {collisions:?}"
                );
            }
        }
    }

    #[test]
    fn paired_class_renders_public_instance_members_as_interface() {
        let field = |ty: Type, visibility: crate::Visibility| crate::FieldSig {
            ty,
            visibility,
            readonly: false,
            optional: false,
            method: false,
            over_prototype: false,
            abstract_property: false,
            doc: None,
            private_name: false,
            inherited_from: None,
        };
        let void_method = || {
            crate::MethodSig::from_function_type(
                &Type::Function {
                    generics: Default::default(),
                    params: Vec::new(),
                    ret: Box::new(Type::Void),
                    predicate: None,
                    has_rest: false,
                    optional: 0,
                },
                false,
            )
            .expect("function type builds MethodSig")
        };

        let mut fields = BTreeMap::new();
        fields.insert(
            "pubField".into(),
            field(Type::Number, crate::Visibility::Public),
        );
        fields.insert(
            "protField".into(),
            field(Type::String, crate::Visibility::Protected),
        );
        fields.insert(
            "privField".into(),
            field(Type::Boolean, crate::Visibility::Private),
        );
        fields.insert(
            "pubAcc".into(),
            field(Type::String, crate::Visibility::Public),
        );
        fields.insert(
            "protAcc".into(),
            field(Type::Number, crate::Visibility::Protected),
        );

        let mut methods = BTreeMap::new();
        methods.insert("pubMethod".into(), void_method());
        methods.insert("protMethod".into(), void_method());
        let mut method_visibility = BTreeMap::new();
        method_visibility.insert("protMethod".into(), crate::Visibility::Protected);

        let accessors = vec![
            crate::AccessorSig::Getter {
                name: "pubAcc".into(),
                ret_ty: Type::String,
                private_name: false,
                abstract_member: false,
            },
            crate::AccessorSig::Getter {
                name: "protAcc".into(),
                ret_ty: Type::Number,
                private_name: false,
                abstract_member: false,
            },
        ];

        let sym = TypeSymbol {
            name: "Sample".into(),
            mangled_name: crate::mangle::prelude("Sample"),
            declaration_span: crate::Span::at(crate::FileId(0)),
            type_only: false,
            kind: TypeKind::Class {
                abstract_class: false,
                generics: Default::default(),
                extends: None,
                implements: Vec::new(),
                fields,
                narrowing_checks: BTreeMap::new(),
                methods,
                method_visibility,
                statics: BTreeMap::new(),
                static_visibility: BTreeMap::new(),
                static_fields: BTreeMap::new(),
                static_accessors: Vec::new(),
                accessors,
                constructor: Vec::new(),
                constructor_visibility: crate::Visibility::Public,
                doc: None,
            },
        };

        let mut out = String::new();
        render_class_as_interface(&mut out, "Sample", &sym, "", "declare ", Some("Base"));
        assert!(
            out.contains("declare interface Sample extends Base {"),
            "{out}"
        );
        assert!(out.contains("  pubField: number;"), "{out}");
        assert!(out.contains("  readonly pubAcc: string;"), "{out}");
        assert!(out.contains("  pubMethod(): void;"), "{out}");
        assert!(!out.contains("protField"), "{out}");
        assert!(!out.contains("privField"), "{out}");
        assert!(!out.contains("protAcc"), "{out}");
        assert!(!out.contains("protMethod"), "{out}");
        assert!(!out.contains("constructor("), "{out}");
    }

    #[test]
    fn lib_submilli_d_ts_renders_readonly_types_without_invalid_modifiers() {
        let lib = render_lib_submilli_d_ts();
        assert!(
            lib.contains("difference<U>(other: ReadonlySet<U>): Set<T>;"),
            "expected ReadonlySet<U> in Set methods"
        );
        assert!(
            !lib.contains("readonly Set<"),
            "unexpected `readonly Set<` modifier in lib.submilli.d.ts"
        );
        assert!(
            !lib.contains("readonly Map<"),
            "unexpected `readonly Map<` modifier in lib.submilli.d.ts"
        );

        let ro_set = Type::Readonly(Box::new(Type::prelude_class("Set", vec![Type::String])));
        let ro_map = Type::Readonly(Box::new(Type::prelude_class(
            "Map",
            vec![Type::String, Type::Number],
        )));
        let ro_prelude_arr = Type::Readonly(Box::new(Type::prelude_interface(
            "Array",
            vec![Type::String],
        )));
        let ro_user_set = Type::Readonly(Box::new(Type::ClassRef {
            package: crate::Package("main".into()),
            name: "Set".into(),
            mangled: crate::mangle::package_symbol("main", "Set"),
            args: Vec::new(),
        }));
        let ro_arr = Type::Readonly(Box::new(Type::Array(Box::new(Type::String))));
        let ro_obj = Type::Readonly(Box::new(Type::Object {
            fields: BTreeMap::from([("x".into(), crate::ObjectField::required(Type::Number))]),
            index: None,
            more_indexes: Vec::new(),
        }));
        let ro_tuple = Type::Readonly(Box::new(Type::Tuple(crate::TupleType {
            elements: vec![Type::Number, Type::String],
            optional: 0,
            variadic: None,
        })));
        let ro_iface = Type::Readonly(Box::new(Type::InterfaceRef {
            package: crate::Package("main".into()),
            name: "Item".into(),
            mangled: crate::mangle::package_symbol("main", "Item"),
            args: Vec::new(),
        }));
        let ro_alias = Type::Readonly(Box::new(Type::Alias {
            package: crate::Package("main".into()),
            name: "Pair".into(),
            mangled: crate::mangle::package_symbol("main", "Pair"),
            args: Vec::new(),
            ty: Box::new(Type::Number),
        }));
        let ro_union = Type::Readonly(Box::new(Type::Union(vec![Type::Number, Type::String])));
        assert_eq!(ts_type(&ro_set), "ReadonlySet<string>");
        assert_eq!(ts_type(&ro_map), "ReadonlyMap<string, number>");
        assert_eq!(ts_type(&ro_prelude_arr), "ReadonlyArray<string>");
        assert_eq!(ts_type(&ro_user_set), "Readonly<Set>");
        assert_eq!(ts_type(&ro_arr), "readonly string[]");
        assert_eq!(ts_type(&ro_obj), "Readonly<{ x: number }>");
        assert_eq!(ts_type(&ro_tuple), "readonly [number, string]");
        assert_eq!(ts_type(&ro_iface), "Readonly<Item>");
        assert_eq!(ts_type(&ro_alias), "Readonly<Pair>");
        assert_eq!(ts_type(&ro_union), "Readonly<number | string>");
        assert_eq!(
            ts_type(&Type::Array(Box::new(ro_set))),
            "ReadonlySet<string>[]"
        );
        assert_eq!(
            ts_type(&Type::Array(Box::new(ro_arr))),
            "(readonly string[])[]"
        );
        assert_eq!(
            ts_type(&Type::Array(Box::new(ro_tuple))),
            "(readonly [number, string])[]"
        );
        assert_eq!(
            ts_type(&Type::Array(Box::new(ro_obj))),
            "Readonly<{ x: number }>[]"
        );
        assert_eq!(
            ts_type(&Type::Array(Box::new(ro_iface))),
            "Readonly<Item>[]"
        );
    }
}
