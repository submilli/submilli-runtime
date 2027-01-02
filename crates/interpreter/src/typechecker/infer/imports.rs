//! Prelude population and explicit-import resolution.
//! Runs before signature inference so imported type names are in scope for function signatures.

use super::diagnostics::with_fact;
use crate::compiler_error::CompilerFailure;
use crate::typescript_messages as ts;

use crate::{
    Diagnostic, Ident, NamespaceSymbol, PackageDeclaration, Severity, StmtKind, Type, TypeKind,
    ValueKind,
};

use super::module_symbols::{ModuleSymbols, NamespaceMembers, NamespaceSymbolSet};
use super::signatures::redeclared_builtin_message;
use super::type_namespace::TypeNamespace;
use super::type_registry::TypeRegistry;
use super::{Inferer, NamespaceBinding, ValueEntry};

/// Register every named type a package declares — top-level plus namespaced —
/// into the FQN registry under the package's name. Namespaced types use the same
/// dotted key [`flatten_namespace_types`] gives the import-scoped namespace, so a
/// `Temporal.Instant`-shaped `InterfaceRef` resolves identically through either.
/// The checker's copy of a prelude symbol whose declaration carries a fact
/// the checker types itself. `None` when the symbol can be used as declared.
pub(in crate::typechecker) fn checker_view(sym: &crate::TypeSymbol) -> Option<crate::TypeSymbol> {
    if super::records::prelude_index_is_descriptive(&sym.mangled_name) {
        let mut stripped = sym.clone();
        if let TypeKind::Interface {
            index,
            more_indexes,
            ..
        } = &mut stripped.kind
        {
            *index = None;
            more_indexes.clear();
        }
        return Some(stripped);
    }
    if sym.mangled_name == crate::mangle::prelude("BigIntConstructor") {
        let mut stripped = sym.clone();
        if let TypeKind::Interface { methods, .. } = &mut stripped.kind {
            methods.remove("fromString");
        }
        return Some(stripped);
    }
    if sym.mangled_name == crate::mangle::prelude("ArrayConstructor") {
        let mut stripped = sym.clone();
        if let TypeKind::Interface {
            call, construct, ..
        } = &mut stripped.kind
        {
            *call = None;
            *construct = None;
        }
        return Some(stripped);
    }
    None
}

pub(super) fn register_package_types<'a>(reg: &mut TypeRegistry<'a>, defs: &'a PackageDeclaration) {
    for (name, sym) in &defs.types {
        let _ = name;
        reg.insert_borrowed(sym);
    }
    for (ns_name, ns) in &defs.namespaces {
        register_namespace_types(reg, &defs.package_name, ns, ns_name);
    }
}

pub(super) fn register_module_types(reg: &mut TypeRegistry, symbols: &ModuleSymbols) {
    for sym in symbols.all_types() {
        reg.insert_owned(sym.clone());
    }
}

fn register_namespace_types<'a>(
    reg: &mut TypeRegistry<'a>,
    package: &str,
    ns: &'a NamespaceSymbol,
    path: &str,
) {
    for (name, sym) in &ns.types {
        let full = format!("{path}.{name}");
        let _ = (package, full);
        reg.insert_borrowed(sym);
    }
    for (sub_name, sub_ns) in &ns.namespaces {
        let sub_path = format!("{path}.{sub_name}");
        register_namespace_types(reg, package, sub_ns, &sub_path);
    }
}

/// Flat copy lets `find_method`/`lookup_named_type` resolve via a single dotted string key
/// without namespace awareness; nested entries stay in `NamespaceSymbol::types` for the dotted-walker.
fn flatten_namespace_types<'a>(
    types: &mut TypeNamespace<'a>,
    package: &'a str,
    ns: &'a NamespaceSymbol,
    path: &str,
) {
    for (name, sym) in &ns.types {
        let full = format!("{path}.{name}");
        types.insert_borrowed(full, package, sym);
    }
    for (sub_name, sub_ns) in &ns.namespaces {
        let sub_path = format!("{path}.{sub_name}");
        flatten_namespace_types(types, package, sub_ns, &sub_path);
    }
}

fn load_namespaces<'a>(
    types: &mut TypeNamespace<'a>,
    namespace_symbols: &mut std::collections::BTreeMap<String, NamespaceSymbolSet<'a>>,
    package: &'a str,
    defs_namespaces: &'a std::collections::BTreeMap<String, NamespaceSymbol>,
) {
    for (name, ns) in defs_namespaces {
        flatten_namespace_types(types, package, ns, name);
        namespace_symbols
            .entry(name.clone())
            .and_modify(|existing| existing.push(ns))
            .or_insert_with(|| NamespaceSymbolSet::new(ns));
    }
}

impl<'a> Inferer<'a> {
    pub(super) fn populate_prelude(&mut self) -> Result<(), CompilerFailure> {
        // Constructor bindings (`Const { ty: InterfaceRef }`) are public by
        // shape; everything else in `prelude.values` is an internal helper
        // (string_concat, …) except the bare globals named here.
        const PUBLIC_PRELUDE_VALUES: [&str; 8] = [
            "NaN",
            "Infinity",
            "isNaN",
            "isFinite",
            "encodeURIComponent",
            "encodeURI",
            "decodeURIComponent",
            "decodeURI",
        ];
        let prelude = self
            .packages_by_name
            .get(crate::mangle::PRELUDE_PACKAGE)
            .copied()
            .ok_or_else(|| {
                super::inference_failure("typechecker requires prelude package declaration")
            })?;
        for (name, sym) in &prelude.types {
            // `Function`, `JSON`, `DateConstructor` and the error classes'
            // constructors are declared so a front end can see them. Binding
            // the names would make them types the checker does not have.
            if matches!(name.as_str(), "Function" | "JSON" | "DateConstructor")
                || crate::runtime::prelude::error::declares_constructor_interface(name)
            {
                continue;
            }
            if let Some(stripped) = checker_view(sym) {
                self.types.insert(
                    name.clone(),
                    crate::mangle::PRELUDE_PACKAGE.to_string(),
                    stripped,
                );
                continue;
            }
            if matches!(
                sym.kind,
                TypeKind::Interface { .. } | TypeKind::Alias { .. } | TypeKind::Class { .. },
            ) {
                self.types
                    .insert_borrowed(name.clone(), crate::mangle::PRELUDE_PACKAGE, sym);
            }
        }
        for (name, sym) in &prelude.values {
            // `JSON` would bind as a constructor (its type is an interface).
            // `assert` is a declared function. Both stay compiler intrinsics.
            // The checker reports every use of `Date`, with its own message.
            // It resolves `Error` and its subclasses as classes.
            if matches!(name.as_str(), "JSON" | "assert" | "Date")
                || crate::runtime::prelude::error::declares_constructor_value(name)
            {
                continue;
            }
            let is_constructor_binding = matches!(
                &sym.kind,
                ValueKind::Const {
                    ty: Type::InterfaceRef { .. },
                    ..
                }
            );
            if is_constructor_binding || PUBLIC_PRELUDE_VALUES.contains(&name.as_str()) {
                self.top_symbols.insert(
                    name.clone(),
                    ValueEntry {
                        declaration_span: sym.declaration_span,
                        package_name: crate::mangle::PRELUDE_PACKAGE.to_string(),
                        symbol_name: sym.name.clone(),
                        kind: sym.kind.clone(),
                        mangled_name: sym.mangled_name.clone(),
                    },
                );
            }
        }
        load_namespaces(
            &mut self.types,
            &mut self.namespace_symbols,
            crate::mangle::PRELUDE_PACKAGE,
            &prelude.namespaces,
        );
        // Host-declared values key their map entries by dispatch key
        // (`submilli:prelude#isNaN`), so the name-keyed pass above misses
        // them — re-scan by symbol name for the public bindings.
        for (name, sym) in &prelude.values {
            if name != &sym.name && PUBLIC_PRELUDE_VALUES.contains(&sym.name.as_str()) {
                self.top_symbols.insert(
                    sym.name.clone(),
                    ValueEntry {
                        declaration_span: sym.declaration_span,
                        package_name: prelude.package_name.clone(),
                        symbol_name: name.clone(),
                        kind: sym.kind.clone(),
                        mangled_name: sym.mangled_name.clone(),
                    },
                );
            }
        }
        for host_name in [
            crate::runtime::NUMBER_MODULE_NAME,
            crate::runtime::TEMPORAL_MODULE_NAME,
        ] {
            let Some(defs) = self.packages_by_name.get(host_name).copied() else {
                continue;
            };
            for (name, sym) in &defs.values {
                if matches!(sym.kind, ValueKind::Function { .. }) {
                    self.top_symbols.insert(
                        name.clone(),
                        ValueEntry {
                            declaration_span: sym.declaration_span,
                            package_name: defs.package_name.clone(),
                            symbol_name: sym.name.clone(),
                            kind: sym.kind.clone(),
                            mangled_name: sym.mangled_name.clone(),
                        },
                    );
                }
            }
            load_namespaces(
                &mut self.types,
                &mut self.namespace_symbols,
                defs.package_name.as_str(),
                &defs.namespaces,
            );
        }
        Ok(())
    }

    /// Build the import-independent FQN type registry: every prelude, host, and
    /// loaded-package type. Runs after [`populate_prelude`](Self::populate_prelude)
    /// so the package set is final; user-declared types are added later, as
    /// [`signatures`](Self::signatures) registers them.
    pub(super) fn populate_type_registry(&mut self) {
        // Transitive dependencies register here and nowhere else — see
        // `compile_package_with_transitive` for why they must resolve without
        // becoming importable.
        let packages: Vec<&crate::PackageDeclaration> = self
            .packages_by_name
            .values()
            .chain(self.type_only_packages.values())
            .copied()
            .collect();
        let test_modules = self.test_modules;
        // A test reaches types its package keeps out of its public surface, through
        // the internal declarations it imports. Registered first, so the public
        // declaration of a class, which keeps its statics, wins.
        if let Some(owner) =
            test_modules.and_then(|test| self.packages_by_name.get(test.owner).copied())
        {
            for sym in owner.runtime_types.values() {
                self.type_registry.insert_borrowed(sym);
            }
        }
        for defs in packages {
            register_package_types(&mut self.type_registry, defs);
        }
        for module in test_modules.iter().flat_map(|test| test.modules.values()) {
            register_package_types(&mut self.type_registry, &module.declaration);
        }
        // Front ends read the prelude declaration, including index signatures
        // and `BigInt.fromString`. The checker types those itself. Its copy
        // omits them so mapped types, `extends`, and constructor assignability
        // stay as they were.
        if let Some(prelude) = self
            .packages_by_name
            .get(crate::mangle::PRELUDE_PACKAGE)
            .copied()
        {
            for sym in prelude.types.values() {
                if let Some(stripped) = checker_view(sym) {
                    self.type_registry.insert_owned(stripped);
                }
            }
        }
    }

    pub(super) fn populate_imports(&mut self) -> Result<(), CompilerFailure> {
        let top_level: Vec<crate::StmtId> = self.ast.top_level.clone();
        for stmt_id in top_level {
            let stmt = self
                .ast
                .try_stmt(stmt_id)
                .map_err(super::arena_failure)?
                .clone();
            let StmtKind::Import {
                module,
                module_span,
                kind,
                doc: _,
            } = stmt.kind
            else {
                continue;
            };

            if crate::source::is_relative_specifier(&module) {
                self.populate_relative_import(&module, module_span, &kind);
                continue;
            }

            let Some(&pkg) = self.packages_by_name.get(module.as_str()) else {
                if let Some(server) = module.strip_prefix("@mcp/") {
                    let help = self.available_mcp_servers_help();
                    self.error_with_help(
                        module_span,
                        ts::cannot_find_module(&module),
                        with_fact(
                            format!(
                                "MCP server `{server}` is unavailable — `{module}` is absent \
                                 from the discovered catalog; check the blueprint's `mcp:` \
                                 block and discovery warnings"
                            ),
                            help,
                        ),
                    );
                    continue;
                }
                if module == crate::runtime::TOOLS_PACKAGE {
                    self.error_with_help(
                        module_span,
                        ts::cannot_find_module(&module),
                        vec![
                            "`@tools` is unavailable — this session offers no application tools"
                                .to_string(),
                            "application tools exist only in an HTTP session whose harness \
                             declared them, under a blueprint with a `tools.call` rule"
                                .to_string(),
                        ],
                    );
                    continue;
                }
                if let Some(ns) = self.prelude_namespace_import(&module, &kind) {
                    if self.prelude_import_is_noop(&kind) {
                        continue;
                    }
                    self.error_with_help(
                        module_span,
                        ts::cannot_find_module(&module),
                        vec![
                            format!("`{ns}` is built in — remove the import and use it directly"),
                            format!(
                                "prelude namespaces ({}) are auto-imported into every module; \
                                 never `import` them",
                                self.prelude_namespace_help_list()
                            ),
                        ],
                    );
                    continue;
                }
                if let Some((message, help)) = crate::stdlib::unavailable_import(&module) {
                    self.error_with_help(
                        module_span,
                        ts::cannot_find_module(&module),
                        with_fact(message, help),
                    );
                    continue;
                }
                // In the closure but not declared here: the types resolve, the
                // import doesn't. Say which, or the reader sees "not found" for
                // a package they can watch being compiled beside this one.
                if self.type_only_packages.contains_key(module.as_str()) {
                    self.error_with_help(
                        module_span,
                        format!(
                            "package `{module}` is not a dependency of `{}`",
                            self.package_name
                        ),
                        vec![format!(
                            "`{module}` is in this package's dependency closure — a dependency \
                             depends on it — so its types resolve, but importing from it needs \
                             `{module}` in this package's own `dependencies`"
                        )],
                    );
                    continue;
                }
                let available = self.available_packages_help();
                self.error_with_help(
                    module_span,
                    ts::cannot_find_module(&module),
                    with_fact(format!("package `{module}` not found"), available),
                );
                continue;
            };
            self.typed_ast
                .imported_packages
                .insert(pkg.package_name.clone());

            for spec in kind.named() {
                self.bind_named_import(pkg, spec);
            }
            if let Some(local_name) = kind.namespace() {
                self.bind_namespace_import(NamespaceMembers::from_package(pkg), local_name);
            }
        }

        Ok(())
    }

    fn populate_relative_import(
        &mut self,
        module: &str,
        module_span: crate::Span,
        kind: &crate::ImportKind,
    ) {
        if !self.package_inference {
            match self.test_modules {
                Some(test) => self.populate_test_module_import(test, module, module_span, kind),
                None => self.reject_relative_import(module, module_span),
            }
            return;
        }
        let resolved = match self.module.resolve_relative(module) {
            Ok(path) => path,
            Err(crate::source::RelativeImportError::EscapesRoot) => {
                self.error_with_help(
                    module_span,
                    ts::cannot_find_module(module),
                    vec![
                        format!(
                            "import escapes package root: `{module}` climbs above the package root"
                        ),
                        "a relative import may not use `..` to leave the package; import a \
                         package specifier or a module at or below the root instead"
                            .to_string(),
                    ],
                );
                return;
            }
        };
        let Some(imported_module) = self.inferred_modules.get(&resolved).cloned() else {
            self.error_with_help(
                module_span,
                ts::cannot_find_module(module),
                with_fact(
                    format!("no such module `{module}`"),
                    self.available_modules_help(),
                ),
            );
            return;
        };
        for spec in kind.named() {
            self.bind_named_relative_import(module, &imported_module, &resolved, spec);
        }
        if let Some(local_name) = kind.namespace() {
            self.bind_namespace_import(
                NamespaceMembers::from_module(self.package_name, &imported_module),
                local_name,
            );
        }
    }

    fn bind_named_relative_import(
        &mut self,
        specifier: &str,
        imported_module: &ModuleSymbols,
        resolved: &crate::ModulePath,
        spec: &crate::ImportSpecifier,
    ) {
        let imported = spec.imported_name.name.as_str();
        let local = &spec.local_name;
        let mut found = false;
        // One error covers both meanings of a name exported as a value and a type.
        let mut value_name_is_taken = false;

        if let Some(val_sym) = imported_module.exported_value(imported) {
            found = true;
            if let Some(existing) = self.top_symbols.get(&local.name) {
                value_name_is_taken = true;
                self.diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    span: local.span,
                    message: self.taken_import_name_message(&local.name),
                    help: vec![],
                    notes: vec![(
                        existing.declaration_span,
                        "previously declared here".to_string(),
                    )],
                });
            } else {
                self.imported_values.insert(local.name.clone());
                self.top_symbols.insert(
                    local.name.clone(),
                    ValueEntry {
                        declaration_span: local.span,
                        package_name: self.package_name.to_string(),
                        symbol_name: imported.to_string(),
                        kind: val_sym.kind.clone(),
                        mangled_name: val_sym.mangled_name.clone(),
                    },
                );
            }
        }

        if let Some(type_sym) = imported_module.exported_type(imported) {
            found = true;
            if self.types.blocking_type(&local.name).is_some() {
                if !value_name_is_taken {
                    self.error_with_help(
                        local.span,
                        ts::duplicate_identifier(&local.name),
                        vec!["the import collides with an existing type".to_string()],
                    );
                }
            } else {
                let mut sym = type_sym.clone();
                sym.name = local.name.clone();
                self.types
                    .insert(local.name.clone(), self.package_name.to_string(), sym);
            }
        }

        if found {
            return;
        }

        let is_private = self
            .inferred_modules
            .get(resolved)
            .is_some_and(|module| module.contains(imported));
        if is_private {
            self.error_with_help(
                spec.imported_name.span,
                ts::declared_but_not_exported(super::diagnostics::quoted(specifier), imported),
                vec![format!(
                    "add `export` to `{imported}` in module `{}` to make it importable",
                    resolved.as_str(),
                )],
            );
            return;
        }

        self.error_with_help(
            spec.imported_name.span,
            super::diagnostics::missing_export_message(
                specifier,
                imported,
                imported_module.exported_names(),
            ),
            imported_module.exports_help(),
        );
    }

    /// Bind a test file's relative import to a non-entry module of its own
    /// package. Anything else a relative path can name is refused: a path out of
    /// the package, a file outside `src/`, and the entry module, which a test
    /// imports by package name like any program.
    fn populate_test_module_import(
        &mut self,
        test: super::TestModules<'a>,
        specifier: &str,
        module_span: crate::Span,
        kind: &crate::ImportKind,
    ) {
        let Ok(resolved) = test.importer.resolve_relative(specifier) else {
            self.error_with_help(module_span, ts::cannot_find_module(specifier), vec![format!(
                    "import escapes package directory: `{specifier}` climbs above the package root"
                ),
                    "a test may import only its own package's `src/` modules by relative path; \
                     import another package by name: `import { … } from \"@org/pkg\"`"
                        .to_string(),
                ]);
            return;
        };
        let to_src = test_relative_src_prefix(test.importer);
        let Some(module_path) = resolved.as_str().strip_prefix("src/") else {
            let file_name = resolved
                .as_str()
                .rsplit('/')
                .next()
                .unwrap_or(resolved.as_str());
            self.error_with_help(
                module_span,
                ts::cannot_find_module(specifier),
                vec![
                    format!("`{specifier}` resolves to `{resolved}`, outside the package's `src/`"),
                    format!(
                        "move shared code into `src/` (e.g. `{to_src}{file_name}`) or import the \
                     other package by name"
                    ),
                ],
            );
            return;
        };
        if module_path == "lib" {
            self.error_with_help(
                module_span,
                ts::cannot_find_module(specifier),
                vec![
                    format!("`{specifier}` is the package's entry module"),
                    format!("import it by name: `from \"{}\"`", test.owner),
                ],
            );
            return;
        }
        let Some(imported) = test.modules.get(&crate::ModulePath::from(module_path)) else {
            let modules: Vec<String> = test
                .modules
                .keys()
                .map(|path| format!("`{to_src}{path}`"))
                .collect();
            let help = if modules.is_empty() {
                vec!["`src/` has no modules besides the entry module".to_string()]
            } else {
                vec![format!("modules in src/: {}", modules.join(", "))]
            };
            self.error_with_help(
                module_span,
                ts::cannot_find_module(specifier),
                with_fact(format!("no such module `{specifier}`"), help),
            );
            return;
        };
        self.typed_ast
            .imported_packages
            .insert(test.owner.to_string());
        let declaration = &imported.declaration;
        for spec in kind.named() {
            let name = spec.imported_name.name.as_str();
            if declaration.values.contains_key(name) || declaration.types.contains_key(name) {
                self.bind_named_import(declaration, spec);
            } else if imported.unexported.contains(name) {
                self.error_with_help(
                    spec.imported_name.span,
                    ts::declared_but_not_exported(super::diagnostics::quoted(specifier), name),
                    vec![format!(
                        "add `export` to `{name}` in `src/{module_path}`; non-entry exports \
                         reach only this package's tests, never programs or `submilli docs`"
                    )],
                );
            } else {
                let mut help = self.package_exports_help(declaration);
                if help.is_empty() {
                    help.push(format!("`{specifier}` exports nothing"));
                }
                help.push(format!(
                    "if the module re-exports `{name}` from another package, import it from that package"
                ));
                self.error_with_help(
                    spec.imported_name.span,
                    super::diagnostics::missing_export_message(
                        specifier,
                        name,
                        declaration
                            .values
                            .keys()
                            .chain(declaration.types.keys())
                            .map(String::as_str),
                    ),
                    help,
                );
            }
        }
        if let Some(local_name) = kind.namespace() {
            self.bind_namespace_import(NamespaceMembers::from_package(declaration), local_name);
        }
    }

    fn available_modules_help(&self) -> Vec<String> {
        let names: Vec<String> = self
            .inferred_modules
            .keys()
            .map(|p| format!("`{}`", p.as_str()))
            .collect();
        if names.is_empty() {
            Vec::new()
        } else {
            vec![format!("modules in this package: {}", names.join(", "))]
        }
    }

    /// Reject a relative-path import (`./util`, `../math`). Cross-module
    /// resolution doesn't exist yet, so a single-file program has no siblings to
    /// resolve against — but a `..` that climbs above the package root is a
    /// distinct structural error that wins over the no-siblings message. The
    /// importer is the root module (its directory is the package root, empty).
    fn reject_relative_import(&mut self, specifier: &str, span: crate::Span) {
        let importer = crate::source::ModulePath::from("");
        let help = match importer.resolve_relative(specifier) {
            Err(crate::source::RelativeImportError::EscapesRoot) => vec![
                format!(
                    "import escapes package root: `{specifier}` climbs above the package's \
                     top-level module"
                ),
                "a relative import may not use `..` to leave the package; import a package \
                 specifier (e.g. `submilli:http`) or a module at or below the root instead"
                    .to_string(),
            ],
            Ok(_canonical) => vec![
                format!(
                    "this package has no sibling modules: `{specifier}` refers to another file, \
                     but this is a single-file program"
                ),
                "inline the code you need, or import from a package specifier (e.g. \
                 `submilli:http`); relative-path imports require a multi-file package"
                    .to_string(),
            ],
        };
        self.error_with_help(span, ts::cannot_find_module(specifier), help);
    }

    /// The auto-imported prelude namespaces: those `populate_prelude` loaded into
    /// `namespace_symbols` (`Math`, `Temporal`, …) plus the `JSON` compiler
    /// intrinsic, which is recognized syntactically rather than as a namespace value.
    fn prelude_namespace_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.namespace_symbols.keys().map(String::as_str).collect();
        names.push("JSON");
        names
    }

    /// If an `import … from '<module>'` targets one of the built-in prelude
    /// namespaces, return its canonical name. Matches the module name
    /// case-insensitively (`'temporal'` → `Temporal`). For named-only imports,
    /// also matches named specifiers exactly (`import { Temporal } from '…'`).
    fn prelude_namespace_import(&self, module: &str, kind: &crate::ImportKind) -> Option<String> {
        let names = self.prelude_namespace_names();
        if let Some(found) = names.iter().find(|n| n.eq_ignore_ascii_case(module)) {
            return Some((*found).to_string());
        }
        if kind.namespace().is_some() {
            return None;
        }
        for spec in kind.named() {
            let imported = spec.imported_name.name.as_str();
            if let Some(found) = names.iter().find(|n| **n == imported) {
                return Some((*found).to_string());
            }
        }
        None
    }

    /// A prelude-namespace import is forgiven when every binding it introduces
    /// already exists under the same name — unaliased named specifiers, or a
    /// `* as` form whose local name is the canonical namespace. Aliases would
    /// need real binding machinery, so they still error.
    fn prelude_import_is_noop(&self, kind: &crate::ImportKind) -> bool {
        let names = self.prelude_namespace_names();
        kind.namespace()
            .is_none_or(|local_name| names.contains(&local_name.name.as_str()))
            && kind.named().iter().all(|spec| {
                spec.local_name.name == spec.imported_name.name
                    && names.contains(&spec.imported_name.name.as_str())
            })
    }

    fn prelude_namespace_help_list(&self) -> String {
        let mut names = self.prelude_namespace_names();
        names.sort_unstable();
        names
            .iter()
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn bind_named_import(&mut self, pkg: &'a PackageDeclaration, spec: &crate::ImportSpecifier) {
        let imported = spec.imported_name.name.as_str();
        let local = &spec.local_name;
        let mut found = false;
        // One error covers both meanings of a name exported as a value and a type.
        let mut value_name_is_taken = false;

        if let Some(val_sym) = pkg.values.get(imported) {
            found = true;
            if let Some(existing) = self.top_symbols.get(&local.name) {
                value_name_is_taken = true;
                let prev_span = existing.declaration_span;
                self.diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    span: local.span,
                    message: self.taken_import_name_message(&local.name),
                    help: vec![],
                    notes: vec![(prev_span, "previously declared here".to_string())],
                });
            } else {
                // Another package's `let` can be rebound by its own functions.
                if matches!(val_sym.kind, ValueKind::Let { .. }) {
                    self.typed_ast
                        .rebindable_globals
                        .insert(val_sym.mangled_name.clone(), imported.to_string());
                }
                self.imported_values.insert(local.name.clone());
                self.top_symbols.insert(
                    local.name.clone(),
                    ValueEntry {
                        declaration_span: local.span,
                        // `imported` is the real export name (pre-alias); `local` may
                        // rename it. Store the unaliased name + origin package.
                        package_name: pkg.package_name.clone(),
                        symbol_name: imported.to_string(),
                        kind: val_sym.kind.clone(),
                        mangled_name: val_sym.mangled_name.clone(),
                    },
                );
            }
        }

        if let Some(type_sym) = pkg.types.get(imported) {
            found = true;
            if self.types.blocking_type(&local.name).is_some() {
                if !value_name_is_taken {
                    self.error_with_help(
                        local.span,
                        ts::duplicate_identifier(&local.name),
                        vec!["the import collides with an existing type".to_string()],
                    );
                }
            } else if local.name == imported {
                self.types
                    .insert_borrowed(local.name.clone(), pkg.package_name.as_str(), type_sym);
            } else {
                let mut sym = type_sym.clone();
                sym.name = local.name.clone();
                self.types
                    .insert(local.name.clone(), pkg.package_name.clone(), sym);
            }
        }

        if !found {
            let exports = Self::missing_export_help(
                &pkg.package_name,
                imported,
                self.package_exports_help(pkg),
            );
            self.error_with_help(
                spec.imported_name.span,
                super::diagnostics::missing_export_message(
                    &pkg.package_name,
                    imported,
                    pkg.values
                        .keys()
                        .chain(pkg.types.keys())
                        .map(String::as_str),
                ),
                exports,
            );
        }
    }

    /// The error for importing a value under a name that is taken. Imports bind
    /// before the file's own declarations, so another import or a built-in has it.
    fn taken_import_name_message(&self, name: &str) -> String {
        if self.imported_values.contains(name) {
            ts::duplicate_identifier(name)
        } else {
            redeclared_builtin_message(name)
        }
    }

    fn bind_namespace_import(&mut self, members: NamespaceMembers<'a>, local_name: &Ident) {
        if let Some(existing) = self.top_symbols.get(&local_name.name) {
            let prev_span = existing.declaration_span;
            self.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                span: local_name.span,
                message: ts::duplicate_identifier(&local_name.name),
                help: vec![format!(
                    "duplicate declaration of `{}` (namespace import collides with an existing \
                     binding)",
                    local_name.name,
                )],
                notes: vec![(prev_span, "previously declared here".to_string())],
            });
            return;
        }
        if let Some(existing) = self.namespace_bindings.get(&local_name.name) {
            let prev_span = existing.declaration_span;
            self.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                span: local_name.span,
                message: ts::duplicate_identifier(&local_name.name),
                help: vec![format!("duplicate namespace import `{}`", local_name.name,)],
                notes: vec![(prev_span, "previously imported here".to_string())],
            });
            return;
        }
        self.namespace_bindings.insert(
            local_name.name.clone(),
            NamespaceBinding {
                members,
                declaration_span: local_name.span,
            },
        );
    }

    fn available_packages_help(&self) -> Vec<String> {
        if self.packages_by_name.is_empty() {
            return Vec::new();
        }
        let mut names: Vec<&str> = self.packages_by_name.keys().copied().collect();
        names.sort();
        vec![format!(
            "packages loaded for this compilation (not the full catalog): {}",
            names
                .iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(", "),
        ), "use your package-discovery tool to list available packages, or check the blueprint configuration".to_string()]
    }

    /// The compiler sees discovered packages, not the blueprint's declarations.
    fn available_mcp_servers_help(&self) -> Vec<String> {
        let mut servers: Vec<&str> = self
            .packages_by_name
            .keys()
            .filter_map(|n| n.strip_prefix("@mcp/"))
            .collect();
        servers.sort();
        if servers.is_empty() {
            return vec!["no MCP servers are currently available; declared servers may need authentication or may have failed discovery".to_string()];
        }
        vec![format!(
            "available MCP servers: {}",
            servers
                .iter()
                .map(|n| format!("`@mcp/{n}`"))
                .collect::<Vec<_>>()
                .join(", "),
        )]
    }

    pub(super) fn package_exports_help(&self, pkg: &PackageDeclaration) -> Vec<String> {
        let mut names: Vec<&str> = pkg
            .values
            .keys()
            .chain(pkg.types.keys())
            .map(String::as_str)
            .collect();
        names.sort();
        names.dedup();
        if names.is_empty() {
            return Vec::new();
        }
        let declarations = crate::packages::render_declarations(pkg);
        let signatures: Vec<_> = declarations
            .lines()
            .filter(|line| {
                line.starts_with("export ")
                    || line.starts_with("declare ")
                    || line.starts_with("function ")
            })
            .take(8)
            .collect();
        let mut help = vec![format!(
            "exports: {}",
            names
                .iter()
                .take(12)
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )];
        if !signatures.is_empty() {
            help.push(format!("module declarations:\n{}", signatures.join("\n")));
        }
        help
    }
}

/// The relative path from a test file's directory to its package's `src/`:
/// `../src/` for `tests/paths.test`.
fn test_relative_src_prefix(importer: &crate::ModulePath) -> String {
    let depth = importer.as_str().matches('/').count();
    let mut prefix = if depth == 0 {
        "./".to_string()
    } else {
        "../".repeat(depth)
    };
    prefix.push_str("src/");
    prefix
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{run, run_with_packages};
    use crate::Severity;

    #[test]
    fn a_name_imported_twice_is_a_duplicate_identifier() {
        let uuid = crate::stdlib::uuid::package_declaration();
        for second in ["v4", "v7 as v4"] {
            let source = format!(
                "import {{ v4 }} from \"submilli:uuid\";\n\
                 import {{ {second} }} from \"submilli:uuid\";\n\
                 function main(): void {{}}"
            );
            let (_ta, diags) = run_with_packages(&source, &[&uuid]);
            assert_eq!(diags.len(), 1, "{second}: {diags:?}");
            assert_eq!(diags[0].message, "Duplicate identifier 'v4'.");
        }
    }

    #[test]
    fn an_import_under_a_built_ins_name_says_so() {
        let uuid = crate::stdlib::uuid::package_declaration();
        let (_ta, diags) = run_with_packages(
            "import { v4 as isNaN } from \"submilli:uuid\";\nfunction main(): void {}",
            &[&uuid],
        );
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(
            diags[0].message,
            "`isNaN` is a built-in and can't be declared again"
        );
    }

    #[test]
    fn a_name_that_is_a_value_and_a_type_is_reported_once_when_imported_twice() {
        let mut package = crate::stdlib::uuid::package_declaration();
        package.types.insert(
            "v4".into(),
            crate::TypeSymbol {
                name: "v4".into(),
                mangled_name: crate::mangle::package_symbol("submilli:uuid", "v4"),
                declaration_span: crate::Span::at(crate::FileId(0)),
                kind: crate::TypeKind::Alias {
                    generics: Default::default(),
                    ty: crate::Type::String,
                    doc: None,
                },
                type_only: false,
            },
        );
        let (_ta, diags) = run_with_packages(
            "import { v4 } from \"submilli:uuid\";\n\
             import { v4 } from \"submilli:uuid\";\n\
             function main(): void {}",
            &[&package],
        );
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(diags[0].message, "Duplicate identifier 'v4'.");
    }

    #[test]
    fn a_relative_import_repeats_and_conflicts_as_a_package_import_does() {
        for (second, message) in [
            (
                "import { id } from \"./util\";",
                "Duplicate identifier 'id'.",
            ),
            (
                "const id: string = \"\";",
                "Import declaration conflicts with local declaration of 'id'.",
            ),
        ] {
            let main = format!("import {{ id }} from \"./util\"; {second}");
            let modules = [
                ("util", "export const id: number = 1;"),
                ("main", main.as_str()),
            ]
            .map(|(name, source)| crate::compile::PackageSourceModule {
                path: name.into(),
                source,
            });
            let (_ta, diags) = crate::compile::typecheck_package_to_typed_ast(
                "@test/pkg",
                "main".into(),
                &modules,
            );
            let errors: Vec<_> = diags
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .map(|d| d.message.as_str())
                .collect();
            assert_eq!(errors, [message], "{second}");
        }
    }

    #[test]
    fn a_declaration_under_an_imported_name_conflicts_with_the_import() {
        let uuid = crate::stdlib::uuid::package_declaration();
        let (_ta, diags) = run_with_packages(
            "import { v4 } from \"submilli:uuid\";\n\
             const v4: number = 1;\n\
             function main(): void {}",
            &[&uuid],
        );
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert_eq!(
            diags[0].message,
            "Import declaration conflicts with local declaration of 'v4'."
        );
    }

    #[test]
    fn relative_import_in_single_file_is_rejected() {
        let (_ta, diags) = run("import { x } from \"./util\";\nfunction main(): void {}");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Cannot find module './util' or its corresponding type declarations.")),
            "expected no-siblings diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn relative_import_escaping_root_is_rejected() {
        let (_ta, diags) = run("import { x } from \"../x\";\nfunction main(): void {}");
        assert!(
            diags.iter().any(|d| d
                .message
                .contains("Cannot find module '../x' or its corresponding type declarations.")),
            "expected escapes-root diagnostic, got: {diags:?}",
        );
    }

    #[test]
    fn parent_climb_escapes_before_sibling_check() {
        let (_ta, diags) = run("import { x } from \"../../x\";\nfunction main(): void {}");
        assert!(
            diags.iter().any(|d| d
                .help
                .iter()
                .any(|h| h.contains("import escapes package root: `../../x`"))),
            "expected escapes-root diagnostic, got: {diags:?}",
        );
        assert!(
            !diags
                .iter()
                .any(|d| d.help.iter().any(|h| h.contains("sibling"))),
            "escape must win over the no-siblings message: {diags:?}",
        );
    }
}
