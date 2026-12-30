//! Import help can be enriched after compilation, when the embedder can lazily
//! consult packages it deliberately left out of the compiler's import table.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::compiler_thread::on_compiler_stack;
use crate::front_end::parse_package_module;
use crate::packages::is_value_bearing_type;
use crate::source_validation::type_name_spans;
use crate::{Diagnostic, FileId, PackageDeclaration, Severity, Span};

#[derive(Default)]
pub struct ImportSuggestions {
    /// Every export a program can use as a value, classes and enums included.
    values: BTreeMap<String, BTreeSet<String>>,
    types: BTreeMap<String, BTreeSet<String>>,
    namespaces: BTreeMap<String, BTreeSet<String>>,
}

impl ImportSuggestions {
    pub fn add_package(&mut self, package: &PackageDeclaration) {
        let module = package.package_name.as_str();
        if !module.starts_with("submilli:") && !module.starts_with('@') {
            return;
        }
        let values = package
            .values
            .iter()
            .filter(|(name, symbol)| !symbol.type_only && *name != "finalizer")
            .map(|(name, _)| name);
        let types_with_a_value = package
            .types
            .iter()
            .filter(|(_, symbol)| !symbol.type_only && is_value_bearing_type(&symbol.kind))
            .map(|(name, _)| name);
        for name in values.chain(types_with_a_value) {
            self.values
                .entry(name.clone())
                .or_default()
                .insert(module.into());
        }
        for name in package.types.keys() {
            self.types
                .entry(name.clone())
                .or_default()
                .insert(module.into());
        }
        if let Some(name) = module.rsplit(['/', ':']).next() {
            self.namespaces
                .entry(name.into())
                .or_default()
                .insert(module.into());
        }
    }

    /// Only the compiler's unresolved-name diagnostics count: other errors also
    /// quote names.
    pub fn needed(diagnostics: &[Diagnostic]) -> bool {
        diagnostics
            .iter()
            .any(|diagnostic| unresolved_name(diagnostic).is_some())
    }

    pub fn enrich(&self, source: &str, diagnostics: &mut [Diagnostic]) {
        let Some(file) = diagnostics
            .iter()
            .find(|diagnostic| unresolved_name(diagnostic).is_some())
            .map(|diagnostic| diagnostic.span.file)
        else {
            return;
        };
        // The sentence is the same for a missing value and a missing type, so
        // the source tells which one the program names.
        let type_spans = type_name_spans_in(source, file);
        for diagnostic in diagnostics {
            let Some(name) = unresolved_name(diagnostic) else {
                continue;
            };
            let after = source
                .get(diagnostic.span.end as usize..)
                .unwrap_or_default()
                .trim_start();
            let is_type = type_spans.contains(&diagnostic.span);
            let namespace = after.starts_with('.') || after.starts_with("?.");
            let namespaces = namespace.then(|| self.namespaces.get(name)).flatten();
            let exports = if is_type {
                self.types.get(name)
            } else {
                self.values.get(name)
            };
            let mut help = Vec::new();
            if let Some(packages) = namespaces {
                for package in packages {
                    help.push(namespace_import_help(name, package));
                }
            } else if let Some(packages) = exports {
                for package in packages {
                    help.push(named_import_help(name, package));
                }
            }
            diagnostic.help.retain(|hint| !help.contains(hint));
            diagnostic.help.extend(help);
        }
    }
}

/// Where `source` names a type. The compiler has already parsed a source with an
/// unresolved name, so this fails only for want of resources, and then a type
/// gets a value's hints.
fn type_name_spans_in(source: &str, file: FileId) -> HashSet<Span> {
    on_compiler_stack(|| {
        let (ast, _) = parse_package_module(source, file).ok()?;
        type_name_spans(&ast, source, file).ok()
    })
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// The name of a "Cannot find name 'x'." error, with or without the "Did you
/// mean" that can follow it.
fn unresolved_name(diagnostic: &Diagnostic) -> Option<&str> {
    if diagnostic.severity != Severity::Error {
        return None;
    }
    let rest = diagnostic.message.strip_prefix("Cannot find name '")?;
    let (name, end) = rest.split_once('\'')?;
    (end == "." || end.starts_with(". Did you mean")).then_some(name)
}

pub(crate) fn named_import_help(name: &str, package: &str) -> String {
    format!("`{name}` is exported by `{package}`\n  add `import {{ {name} }} from \"{package}\";`")
}

pub(crate) fn namespace_import_help(name: &str, package: &str) -> String {
    format!("`{name}` is a module; import it first:\n  import {name} from \"{package}\";")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::typescript_messages as ts;
    use crate::{TypeKind, TypeSymbol};

    fn unresolved(name: &str, source: &str) -> Diagnostic {
        let start = source.find(name).unwrap() as u32;
        Diagnostic {
            severity: Severity::Error,
            span: Span::new(FileId(0), start, start + name.len() as u32).unwrap(),
            message: ts::cannot_find_name(name),
            help: Vec::new(),
            notes: Vec::new(),
        }
    }

    #[test]
    fn missing_import_hints_merge_in_package_order_without_repeating_existing_help() {
        let mut suggestions = ImportSuggestions::default();
        for name in ["@z/uuid", "@a/uuid"] {
            let mut package = crate::stdlib::uuid::package_declaration();
            package.package_name = name.into();
            suggestions.add_package(&package);
        }
        let source = "v4()";
        let mut diagnostic = unresolved("v4", source);
        diagnostic.help = vec![
            "did you mean `v5`?".into(),
            named_import_help("v4", "@z/uuid"),
        ];
        let mut diagnostics = vec![diagnostic];
        suggestions.enrich(source, &mut diagnostics);
        suggestions.enrich(source, &mut diagnostics);
        assert_eq!(
            diagnostics[0].help,
            vec![
                "did you mean `v5`?".into(),
                named_import_help("v4", "@a/uuid"),
                named_import_help("v4", "@z/uuid"),
            ]
        );
    }

    #[test]
    fn missing_import_hints_only_suggest_namespaces_for_member_access() {
        let mut suggestions = ImportSuggestions::default();
        suggestions.add_package(&crate::stdlib::uuid::package_declaration());
        for source in ["uuid.v4()", "uuid ?.v4()"] {
            let mut diagnostics = vec![unresolved("uuid", source)];
            suggestions.enrich(source, &mut diagnostics);
            assert_eq!(
                diagnostics[0].help,
                vec![namespace_import_help("uuid", "submilli:uuid")]
            );
        }
        let mut diagnostics = vec![unresolved("uuid", "uuid")];
        suggestions.enrich("uuid", &mut diagnostics);
        assert!(diagnostics[0].help.is_empty());
    }

    #[test]
    fn missing_import_hints_cover_types_and_names_with_a_suggestion() {
        let mut suggestions = ImportSuggestions::default();
        suggestions.add_package(&crate::stdlib::http::package_declaration());
        let source = "let r: Response;";
        let mut diagnostic = unresolved("Response", source);
        diagnostic.message = ts::cannot_find_name_did_you_mean("Response", "Respond");
        let mut diagnostics = vec![diagnostic];
        suggestions.enrich(source, &mut diagnostics);
        assert_eq!(
            diagnostics[0].help,
            vec![named_import_help("Response", "submilli:http")]
        );
    }

    #[test]
    fn missing_import_hints_follow_whether_the_name_is_read_as_a_type() {
        let alias = TypeKind::Alias {
            generics: Default::default(),
            ty: crate::Type::String,
            doc: None,
        };
        let number_enum = TypeKind::NumberEnum {
            variants: Default::default(),
            doc: None,
        };
        let mut suggestions = ImportSuggestions::default();
        for (package, name, kind, type_only) in [
            ("@a/alias", "Foo", alias, false),
            ("@b/enum", "Foo", number_enum.clone(), false),
            ("@c/type-only", "Foo", number_enum, true),
        ] {
            suggestions.add_package(&package_with_type(package, name, kind, type_only));
        }
        let mut value = crate::stdlib::uuid::package_declaration();
        value.package_name = "@d/value".into();
        let v4 = value.values.remove("v4").unwrap();
        value.values.insert("Foo".into(), v4);
        suggestions.add_package(&value);
        value.package_name = "@e/type-only-value".into();
        value.values.get_mut("Foo").unwrap().type_only = true;
        suggestions.add_package(&value);

        let types: &[&str] = &["@a/alias", "@b/enum", "@c/type-only"];
        let values: &[&str] = &["@b/enum", "@d/value"];
        for (source, packages) in [
            ("const a: Foo = 1;", types),
            ("const a: Foo<string>[] = [];", types),
            ("const a: (Foo) = 1;", types),
            ("const { a }: Foo = { a: 1 };", types),
            ("function f(a: { b: Foo }): void {}", types),
            ("function f<T>(): void {} f<Foo>();", types),
            ("function f<T extends Foo>(a: T): void {}", types),
            ("const f = <T extends Foo>(a: T): void => {};", types),
            ("type F = <T extends Foo>(a: T) => void;", types),
            ("type F = { m<T extends Foo>(a: T): void };", types),
            ("const a = 1 as Foo;", types),
            ("interface A extends Foo {}", types),
            ("class A implements Foo {}", types),
            ("const a = Foo;", values),
            ("Foo();", values),
            ("new Foo();", values),
            ("Foo.Bar;", values),
            ("const a = 1 < Foo;", values),
            ("let a: typeof Foo;", values),
            ("class B {} const a = new B() instanceof Foo;", values),
            ("class A extends Foo {}", values),
        ] {
            let (_, mut diagnostics) = crate::compile::typecheck_to_typed_ast(source, FileId(0));
            suggestions.enrich(source, &mut diagnostics);
            let missing = diagnostics
                .iter()
                .find(|diagnostic| unresolved_name(diagnostic) == Some("Foo"))
                .unwrap_or_else(|| panic!("{source}: {diagnostics:?}"));
            let imports: Vec<&String> = missing
                .help
                .iter()
                .filter(|help| help.contains("is exported by"))
                .collect();
            let expected: Vec<String> = packages
                .iter()
                .map(|package| named_import_help("Foo", package))
                .collect();
            assert_eq!(imports, expected.iter().collect::<Vec<_>>(), "{source}");
        }
    }

    fn package_with_type(
        package: &str,
        name: &str,
        kind: TypeKind,
        type_only: bool,
    ) -> PackageDeclaration {
        let mut declaration = PackageDeclaration::with_package(package);
        declaration.types.insert(
            name.into(),
            TypeSymbol {
                name: name.into(),
                mangled_name: crate::mangle::package_symbol(package, name),
                declaration_span: Span::at(FileId(0)),
                kind,
                type_only,
            },
        );
        declaration
    }

    #[test]
    fn unrelated_errors_and_warnings_do_not_trigger_import_lookup() {
        let mut diagnostic = unresolved("v4", "v4");
        diagnostic.severity = Severity::Warning;
        assert!(!ImportSuggestions::needed(&[diagnostic.clone()]));
        diagnostic.severity = Severity::Error;
        diagnostic.message = "Cannot assign to 'v4' because it is a constant.".into();
        assert!(!ImportSuggestions::needed(&[diagnostic]));
    }
}
