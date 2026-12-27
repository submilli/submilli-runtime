//! Standard-library packages user code reaches via `import` —
//! `submilli:cost` / `submilli:crypto` / `submilli:embedding` / `submilli:fs` / `submilli:http` / `submilli:llm` /
//! `submilli:secrets` / `submilli:security` / `submilli:session` /
//! `submilli:url` / `submilli:uuid`.
//!
//! Every package is pure Rust host functions registered directly under its
//! package name; the linker resolves user imports with no Wasm shim modules
//! and no Wasm module instantiation. Host-backed classes initialize their
//! vtables separately for each store.

pub(crate) mod abi;
pub mod agents;
pub mod capabilities;
pub(crate) mod checked_call;
pub mod code;
pub mod cost;
pub mod crypto;
pub mod csv;
pub(crate) mod dot_segments;
pub mod embedding;
pub mod fs;
/// Function-authoring package (`submilli:functions`). Deliberately absent from
/// [`stdlib_package_declarations`] and [`install_host_functions`]: only
/// functions compiled into `@functions` may import it.
pub mod functions;
pub mod git;
pub mod http;
pub mod human;
pub(crate) mod json_schema;
pub mod llm;
pub mod secrets;
pub mod security;
pub mod session;
pub mod shared;
pub mod skills;
/// Test-authoring package. Deliberately absent from
/// [`stdlib_package_declarations`] and [`install_host_functions`]: only
/// `submilli build test` makes it importable (by passing its declaration into
/// the compile and installing it directly), so `submilli run` rejects
/// `import ... from "submilli:test"` as not found.
pub mod test;
pub mod url;
pub mod uuid;
pub mod variables;
pub mod ws;

use wasmtime::Linker;

use crate::runtime::StoreData;
use crate::{PackageDeclaration, Type};

/// A standard-library package that exists only when the embedder provides it.
///
/// Each one is backed by a provider trait the harness implements. An embedder
/// that does not enable a package gets none of it: the package cannot be
/// imported, discovery and the capability catalog do not list it, and its host
/// functions are not installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum OptionalPackage {
    /// `submilli:agents`, backed by [`AgentProvider`](crate::runtime::AgentProvider).
    Agents,
    /// `submilli:skills`, backed by [`SkillProvider`](crate::runtime::SkillProvider).
    Skills,
}

impl OptionalPackage {
    pub const ALL: &'static [OptionalPackage] = &[Self::Agents, Self::Skills];

    pub const fn module_name(self) -> &'static str {
        match self {
            Self::Agents => agents::MODULE_NAME,
            Self::Skills => skills::MODULE_NAME,
        }
    }

    pub fn from_module_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|package| package.module_name() == name)
    }

    fn package_declaration(self) -> PackageDeclaration {
        match self {
            Self::Agents => agents::package_declaration(),
            Self::Skills => skills::package_declaration(),
        }
    }

    fn install(self, linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
        match self {
            Self::Agents => agents::install(linker),
            Self::Skills => skills::install(linker),
        }
    }

    const fn bit(self) -> u8 {
        match self {
            Self::Agents => 1,
            Self::Skills => 1 << 1,
        }
    }
}

/// The standard library an embedder offers its programs: the core packages
/// every embedder has, plus the [`OptionalPackage`]s it enables.
///
/// Compiling, discovery, the capability catalog and host-function installation
/// all read the same set, so a package is either fully present or fully absent.
/// The discovery methods (`docs`, `search`, `resolve`, …) are in
/// [`crate::packages`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Stdlib {
    optional: u8,
}

impl Stdlib {
    /// The core packages only, what `submilli run` and the server offer.
    pub const fn core() -> Self {
        Stdlib { optional: 0 }
    }

    #[must_use]
    pub const fn with(self, package: OptionalPackage) -> Self {
        Stdlib {
            optional: self.optional | package.bit(),
        }
    }

    pub const fn enables(self, package: OptionalPackage) -> bool {
        self.optional & package.bit() != 0
    }

    pub fn optional_packages(self) -> impl Iterator<Item = OptionalPackage> {
        OptionalPackage::ALL
            .iter()
            .copied()
            .filter(move |package| self.enables(*package))
    }

    /// Whether `name` is a package of this set.
    pub fn contains_module(self, name: &str) -> bool {
        OptionalPackage::from_module_name(name).map_or_else(
            || {
                core_package_declarations()
                    .iter()
                    .any(|defs| defs.package_name == name)
            },
            |package| self.enables(package),
        )
    }

    /// Every package of this set, sorted by name.
    pub fn package_declarations(self) -> Vec<PackageDeclaration> {
        let mut declarations = core_package_declarations();
        declarations.extend(
            self.optional_packages()
                .map(OptionalPackage::package_declaration),
        );
        // Codegen emits imports in this order, so sorting keeps builds byte-for-byte stable.
        declarations.sort_by(|a, b| a.package_name.cmp(&b.package_name));
        declarations
    }

    pub fn install_host_functions(self, linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
        install_core_host_functions(linker)?;
        for package in self.optional_packages() {
            package.install(linker)?;
        }
        Ok(())
    }
}

/// Why `module` cannot be imported though it names a standard-library package,
/// as a message and its help lines. `None` when `module` is no such package.
///
/// Reached only for a package missing from the declarations the compile was
/// given, so an optional package here is one the embedder did not enable.
pub(crate) fn unavailable_import(module: &str) -> Option<(String, Vec<String>)> {
    if module == test::MODULE_NAME {
        return Some((
            format!("package `{module}` not found"),
            vec![
                "`submilli:test` is only available to test files run via `submilli build test`; it is not importable from a program run with `submilli run`"
                    .to_string(),
            ],
        ));
    }
    if module == functions::MODULE_NAME {
        return Some((
            format!("package `{module}` not found"),
            vec![
                "`submilli:functions` is only available to functions compiled into `@functions`; it is not importable from a program or package"
                    .to_string(),
            ],
        ));
    }
    if crate::functions::is_functions_module_name(module) {
        return Some((
            format!("package `{module}` is not available"),
            vec![
                "`@functions` is only available to a program when the harness provides functions, and functions cannot import `@functions`"
                    .to_string(),
            ],
        ));
    }
    let package = OptionalPackage::from_module_name(module)?;
    Some((
        format!("package `{module}` is not available in this harness"),
        vec![format!(
            "`{}` exists only where the harness running the program provides it",
            package.module_name()
        )],
    ))
}

/// `readonly element[]`: how a host package declares an array it only reads. A
/// mutable array is invariant, so a caller's `string[]` is no
/// `(string | Prompt)[]`, but it is a `readonly (string | Prompt)[]`.
pub(crate) fn read_only_array(element: Type) -> Type {
    Type::Readonly(Box::new(Type::Array(Box::new(element))))
}

/// The core packages: what [`Stdlib::core`] offers.
pub fn stdlib_package_declarations() -> Vec<PackageDeclaration> {
    Stdlib::core().package_declarations()
}

pub fn install_host_functions(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    Stdlib::core().install_host_functions(linker)
}

fn core_package_declarations() -> Vec<PackageDeclaration> {
    vec![
        // Alphabetical by package name; codegen import-emission relies on this order.
        code::package_declaration(),
        cost::package_declaration(),
        crypto::package_declaration(),
        csv::package_declaration(),
        embedding::package_declaration(),
        fs::package_declaration(),
        git::package_declaration(),
        http::package_declaration(),
        human::package_declaration(),
        llm::package_declaration(),
        secrets::package_declaration(),
        security::package_declaration(),
        session::package_declaration(),
        url::package_declaration(),
        uuid::package_declaration(),
        variables::package_declaration(),
        ws::package_declaration(),
    ]
}

fn install_core_host_functions(linker: &mut Linker<StoreData>) -> wasmtime::Result<()> {
    code::install(linker)?;
    cost::install(linker)?;
    crypto::install(linker)?;
    csv::install(linker)?;
    embedding::install(linker)?;
    fs::install(linker)?;
    git::install(linker)?;
    http::install(linker)?;
    human::install(linker)?;
    llm::install(linker)?;
    secrets::install(linker)?;
    security::install(linker)?;
    session::install(linker)?;
    url::install(linker)?;
    uuid::install(linker)?;
    variables::install(linker)?;
    ws::install(linker)?;
    Ok(())
}

/// Every host-backed interface of every package, optional ones included.
pub(crate) fn host_views() -> impl Iterator<Item = &'static abi::HostView> {
    [
        embedding::HOST_VIEWS,
        fs::HOST_VIEWS,
        http::HOST_VIEWS,
        skills::HOST_VIEWS,
        url::HOST_VIEWS,
    ]
    .into_iter()
    .flatten()
    .copied()
}

/// Initialize host-backed standard-library classes for this store.
pub(crate) fn install_store_bound(
    linker: &mut Linker<StoreData>,
    store: &mut wasmtime::Store<StoreData>,
) -> wasmtime::Result<()> {
    git::class::install(linker, store)
}

#[cfg(test)]
mod optional_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// A mutable array is invariant, so a parameter declared as one refuses a
    /// caller's array of a narrower element, and a `readonly` array.
    #[test]
    fn host_functions_take_read_only_arrays() {
        fn takes_mutable_array(ty: &Type) -> bool {
            match ty {
                Type::Array(_) => true,
                Type::Readonly(array) => {
                    matches!(array.as_ref(), Type::Array(element) if takes_mutable_array(element))
                }
                Type::Union(members) => members.iter().any(takes_mutable_array),
                Type::Object { fields, .. } => {
                    fields.values().any(|field| takes_mutable_array(&field.ty))
                }
                _ => false,
            }
        }

        let all = Stdlib::core()
            .with(OptionalPackage::Agents)
            .with(OptionalPackage::Skills);
        let mut functions = Vec::new();
        for defs in all.package_declarations() {
            for value in defs.values.values() {
                if let crate::ValueKind::Function {
                    params, overloads, ..
                } = &value.kind
                {
                    functions.push((value.mangled_name.clone(), params.clone()));
                    for overload in overloads {
                        functions.push((value.mangled_name.clone(), overload.params.clone()));
                    }
                }
            }
            for symbol in defs.types.values() {
                let (crate::TypeKind::Interface { methods, .. }
                | crate::TypeKind::Class { methods, .. }) = &symbol.kind
                else {
                    continue;
                };
                for (name, method) in methods {
                    for signature in method.signatures() {
                        let mangled = crate::mangle::extend(&symbol.mangled_name, name);
                        functions.push((mangled, signature.params));
                    }
                }
            }
        }
        assert!(functions.len() > 50, "{} functions", functions.len());
        for (function, params) in functions {
            for param in params.iter().filter(|param| !param.rest) {
                assert!(
                    !takes_mutable_array(&param.ty),
                    "{function} takes `{}: {}`",
                    param.name,
                    param.ty
                );
            }
        }
    }

    /// The option objects a program passes hold arrays the host only reads too.
    #[test]
    fn a_program_can_pass_its_read_only_arrays_to_host_functions() {
        let source = r#"
            import llm, { Prompt } from "submilli:llm";
            import embedding from "submilli:embedding";
            import csv from "submilli:csv";
            import http from "submilli:http";
            import ws from "submilli:ws";
            import code from "submilli:code";
            import { ask, Question, Choice, DismissParamValue } from "submilli:human";

            const names: readonly string[] = ["a", "b"];
            const rows: readonly (readonly string[])[] = [names];
            const choices: readonly Choice[] = [{ value: "a", label: "A" }];
            const question: Question = { text: "Which?", answer: "choice", choices };
            const questions: readonly Question[] = [question];
            const prompt: Prompt = { prompt: "Read", files: names };
            const prompts: readonly (string | Prompt)[] = ["Hi", prompt];

            function main(): void {
                llm.texts("m", names);
                llm.texts("m", prompts);
                llm.batch<string>("m", prompts);
                llm.text("m", "p", names);
                embedding.embed("m", names, "query");
                csv.stringify(rows);
                csv.parseRecords("a,b", { columns: names });
                http.post("https://example.com", names);
                ws.exchange("wss://example.com", names, { subprotocols: names });
                code.search("x", { include: names, exclude: names });
                ask(questions);
                const bytes: readonly number[] = [1, 2];
                Uint8Array.fromArray(bytes);
                new Uint8Array(bytes);
                const dismissed: DismissParamValue = names;
            }
        "#;
        crate::compile::typecheck(source, crate::FileId(0)).expect("read-only arrays are accepted");
    }

    /// Runtime-generic hosts declare their descriptor ABI independently of
    /// additional compile-time schema policies.
    #[test]
    fn runtime_generic_host_functions_declare_their_descriptor_abi() {
        let all = Stdlib::core()
            .with(OptionalPackage::Agents)
            .with(OptionalPackage::Skills);
        let mut seen = Vec::new();
        for defs in all.package_declarations() {
            for mangled in &defs.runtime_generics {
                seen.push(mangled.as_str().to_string());
            }
        }
        seen.sort();
        assert_eq!(
            seen,
            [
                "submilli:agents#run",
                "submilli:http#Response#json",
                "submilli:llm#batch",
                "submilli:llm#call",
                "submilli:session#get",
            ],
            "the host functions that read their type descriptors"
        );
    }

    /// Every `Direct` interface is a host-backed value whose getters,
    /// `JSON.stringify` and string all read its view, so each needs one listing
    /// exactly its declared properties, and its `toString` when it declares one.
    #[test]
    fn every_host_backed_interface_has_a_view_of_its_members() {
        let mut declared = std::collections::BTreeMap::new();
        let all = Stdlib::core()
            .with(OptionalPackage::Agents)
            .with(OptionalPackage::Skills);
        for defs in all.package_declarations() {
            for (name, symbol) in &defs.types {
                if let crate::TypeKind::Interface {
                    properties,
                    methods,
                    dispatch: crate::Dispatch::Direct,
                    ..
                } = &symbol.kind
                {
                    let names: std::collections::BTreeSet<String> =
                        properties.keys().cloned().collect();
                    declared.insert(
                        (defs.package_name.clone(), name.as_str().to_string()),
                        (names, methods.contains_key("toString")),
                    );
                }
            }
        }
        let mut viewed = std::collections::BTreeMap::new();
        for view in host_views() {
            let names: std::collections::BTreeSet<String> = view
                .properties
                .iter()
                .map(|(name, _)| (*name).to_string())
                .collect();
            assert_eq!(
                names.len(),
                view.properties.len(),
                "{} repeats a property",
                view.interface
            );
            viewed.insert(
                (view.module.to_string(), view.interface.to_string()),
                (names, view.own_to_string.is_some()),
            );
        }
        assert_eq!(viewed, declared);
    }

    /// Host-backed values are told apart by their backing struct, so no two
    /// interfaces' layouts may canonicalize to one type: a value would print
    /// the other interface's name.
    #[test]
    fn every_view_has_a_backing_struct_of_its_own() {
        let engine = crate::RuntimeConfig::default().engine().unwrap();
        let mut seen: Vec<(wasmtime::StructType, &abi::HostView)> = Vec::new();
        for view in host_views() {
            let backing = (view.backing)(&engine).unwrap();
            for (other, earlier) in &seen {
                assert!(
                    *other != backing,
                    "{} and {} share a layout",
                    earlier.interface,
                    view.interface
                );
            }
            seen.push((backing, view));
        }
    }

    /// Every subset of the optional packages.
    fn every_set() -> Vec<Stdlib> {
        let mut sets = vec![Stdlib::core()];
        for package in OptionalPackage::ALL {
            let with: Vec<Stdlib> = sets.iter().map(|set| set.with(*package)).collect();
            sets.extend(with);
        }
        sets
    }

    #[test]
    fn declarations_are_sorted_for_every_set() {
        for set in every_set() {
            let names: Vec<String> = set
                .package_declarations()
                .into_iter()
                .map(|defs| defs.package_name)
                .collect();
            let mut sorted = names.clone();
            sorted.sort();
            assert_eq!(names, sorted, "{set:?}");
        }
    }

    #[test]
    fn a_set_contains_exactly_its_packages() {
        for set in every_set() {
            let names: Vec<String> = set
                .package_declarations()
                .into_iter()
                .map(|defs| defs.package_name)
                .collect();
            for name in &names {
                assert!(set.contains_module(name), "{set:?} misses {name}");
            }
            for package in OptionalPackage::ALL {
                assert_eq!(
                    names.iter().any(|name| name == package.module_name()),
                    set.enables(*package),
                    "{set:?} and {package:?}"
                );
            }
        }
    }

    #[test]
    fn core_is_the_global_list() {
        let core: Vec<String> = Stdlib::core()
            .package_declarations()
            .into_iter()
            .map(|defs| defs.package_name)
            .collect();
        let global: Vec<String> = stdlib_package_declarations()
            .into_iter()
            .map(|defs| defs.package_name)
            .collect();
        assert_eq!(core, global);
        assert!(!Stdlib::core().contains_module(test::MODULE_NAME));
    }
}
