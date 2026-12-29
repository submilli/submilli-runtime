//! A package's tests import its non-entry modules by relative path; only a
//! test build of the package exports them (SUB-1236).

use std::collections::{BTreeMap, BTreeSet};

use submilli_engine::compile::{
    compile_package_request, compile_parsed_script, package_modules, package_sources,
};
use submilli_engine::runtime::{
    LinkedPackageModule, StoreData, Vfs, install_package_modules_async, install_runtime_async,
    install_tenant_limits,
};
use submilli_engine::{
    CompiledPackage, EngineFrontEnd, FileId, FrontEnd, ModulePath, PackageDeclaration,
    PackageRequest, PackageSourceModule, PackageSurface, PackageTest, PackageTestSurface,
    RuntimeConfig, ScriptOwner, ScriptRequest, Severity, Stdlib, compile_script,
    dispatch_main_async, runtime_declarations, script_request,
};
use wasmtime::{Linker, Module};

const PACKAGE: &str = "@test/paths";

const LIB: &str = r#"
import { customerPath } from "./paths";
/** The length of a customer path. @returns its length */
export function answer(): number { return customerPath("c").length; }
"#;

const PATHS: &str = r#"
export const BASE: string = "/v1";
export let counter: number = 0;
export interface Route { path: string; depth: number }
export function customerPath(id: string): string {
  counter = counter + 1;
  return BASE + "/customers/" + id;
}
export function route(id: string): Route { return { path: customerPath(id), depth: 2 }; }
export function first<T>(items: T[]): T { return items[0]; }
export class Builder {
  private parts: string[] = [];
  static separator: string = "/";
  static create(): Builder { return new Builder(); }
  add(part: string): Builder { this.parts.push(part); return this; }
  build(): string { return this.parts.join(Builder.separator); }
}
export function makeBuilder(): Builder { return new Builder(); }
class Base { greet(): string { return "hi"; } }
export class Derived extends Base { name(): string { return "d"; } }
function notExported(): number { return 1; }
"#;

fn modules<'a>(entries: &[(&str, &'a str)]) -> Vec<PackageSourceModule<'a>> {
    entries
        .iter()
        .map(|(path, source)| PackageSourceModule {
            path: ModulePath::from(*path),
            source,
        })
        .collect()
}

fn compile(entries: &[(&str, &str)], surface: PackageSurface) -> CompiledPackage {
    compile_as(&EngineFrontEnd, PACKAGE, entries, surface, &[])
}

fn compile_as(
    front_end: &dyn FrontEnd,
    name: &str,
    entries: &[(&str, &str)],
    surface: PackageSurface,
    dependencies: &[&PackageDeclaration],
) -> CompiledPackage {
    let stdlib = Stdlib::core().package_declarations();
    let stdlib: Vec<&PackageDeclaration> = stdlib.iter().collect();
    let sources = package_sources(&modules(entries)).expect("sources");
    let package_modules = package_modules(&sources);
    let runtime = runtime_declarations();
    let config = BTreeMap::new();
    compile_package_request(
        front_end,
        &PackageRequest {
            name,
            root_module: &ModulePath::from("lib"),
            modules: &package_modules,
            sources: &sources,
            prelude: runtime.prelude,
            host: runtime.host,
            stdlib: &stdlib,
            dependencies,
            transitive: &[],
            config: Some(&config),
            surface,
        },
    )
    .expect("package compiles")
}

fn paths_package(surface: PackageSurface) -> CompiledPackage {
    compile(&[("lib", LIB), ("paths", PATHS)], surface)
}

fn export_names(wasm: &[u8]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        if let wasmparser::Payload::ExportSection(exports) = payload.expect("valid module") {
            for export in exports {
                names.insert(export.expect("valid export").name.to_string());
            }
        }
    }
    names
}

fn compile_test(
    package: &CompiledPackage,
    importer: &str,
    source: &str,
) -> Result<submilli_engine::CompiledScript, Vec<String>> {
    compile_test_with(&[], package, importer, source)
}

/// Compile a test of `package`, which depends on `dependencies`.
fn compile_test_with(
    dependencies: &[&CompiledPackage],
    package: &CompiledPackage,
    importer: &str,
    source: &str,
) -> Result<submilli_engine::CompiledScript, Vec<String>> {
    let declarations: Vec<&PackageDeclaration> = dependencies
        .iter()
        .chain([&package])
        .map(|package| &package.declaration)
        .collect();
    let no_modules = PackageTestSurface::default();
    let stdlib = Stdlib::core().package_declarations();
    let stdlib: Vec<&PackageDeclaration> = stdlib.iter().collect();
    let importer = ModulePath::from(importer);
    let request = ScriptRequest {
        owner: ScriptOwner::Test(PackageTest {
            owner: &package.declaration,
            surface: package.test_surface.as_ref().unwrap_or(&no_modules),
            importer: &importer,
        }),
        dependencies: &declarations,
        ..script_request(&stdlib)
    };
    compile_parsed_script(
        EngineFrontEnd.parse_script(source.to_owned(), FileId(0)),
        "paths.test.ts",
        &request,
    )
    .map_err(|error| {
        error
            .into_diagnostics(FileId(0))
            .into_iter()
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .map(|diagnostic| format!("{} | {}", diagnostic.message, diagnostic.help.join(" ")))
            .collect()
    })
}

fn run_test(package: &CompiledPackage, source: &str) -> String {
    run_test_with(&[], package, source)
}

fn run_test_with(
    dependencies: &[&CompiledPackage],
    package: &CompiledPackage,
    source: &str,
) -> String {
    let compiled = compile_test_with(dependencies, package, "tests/paths.test", source)
        .expect("test compiles");
    let config = RuntimeConfig::default();
    let engine = config.engine_async().unwrap();
    let data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().unwrap());
    let mut store = config.store_async(&engine, data).unwrap();
    install_tenant_limits(&mut store);
    let mut linker = Linker::new(&engine);
    let packages: Vec<(&CompiledPackage, Module)> = dependencies
        .iter()
        .copied()
        .chain([package])
        .map(|package| (package, Module::new(&engine, &package.wasm).unwrap()))
        .collect();
    let linked: Vec<LinkedPackageModule> = packages
        .iter()
        .map(|(package, module)| LinkedPackageModule {
            module,
            declaration: &package.declaration,
            type_info: &package.type_info,
        })
        .collect();
    let module = Module::new(&engine, &compiled.wasm).unwrap();
    pollster::block_on(async {
        install_runtime_async(&mut linker, &mut store)
            .await
            .unwrap();
        install_package_modules_async(&mut linker, &mut store, &linked)
            .await
            .unwrap();
        store
            .data_mut()
            .install_type_info(compiled.type_info.clone());
        let instance = linker.instantiate_async(&mut store, &module).await.unwrap();
        let _watchdog = config.arm_timeout(&engine).unwrap();
        dispatch_main_async(&mut store, &instance)
            .await
            .unwrap()
            .expect("main result")
    })
}

#[test]
fn only_a_test_build_exports_non_entry_modules() {
    let public = paths_package(PackageSurface::Public);
    let test = paths_package(PackageSurface::WithTestModules);

    let internal = format!("mod:{PACKAGE}#paths#customerPath");
    let internal_static = format!("mod:{PACKAGE}#paths#Builder#static#create");
    let public_exports = export_names(&public.wasm);
    let test_exports = export_names(&test.wasm);
    assert!(!public_exports.contains(&internal), "{public_exports:?}");
    assert!(!public_exports.contains(&internal_static));
    assert!(test_exports.contains(&internal), "{test_exports:?}");
    assert!(test_exports.contains(&internal_static), "{test_exports:?}");
    assert!(public_exports.is_subset(&test_exports));

    assert_eq!(public.test_surface, None);
    let surface = test.test_surface.as_ref().expect("test surface");
    assert_eq!(
        surface
            .modules
            .keys()
            .map(ModulePath::as_str)
            .collect::<Vec<_>>(),
        ["paths"]
    );
    // The source surface is the same. Internal functions widen their Wasm
    // signatures in a test build, since a test can pass them any value.
    assert_eq!(public.declaration.values, test.declaration.values);
    assert_eq!(public.declaration.types, test.declaration.types);
    assert_eq!(
        public.declaration.runtime_types,
        test.declaration.runtime_types
    );
    let answer = submilli_engine::mangle::package_symbol(PACKAGE, "answer");
    assert_eq!(
        public.declaration.runtime_functions.get(&answer),
        test.declaration.runtime_functions.get(&answer)
    );
    assert_eq!(public.required_capabilities, test.required_capabilities);
    assert_eq!(public.authority_map, test.authority_map);
    assert_eq!(public.warnings, test.warnings);
}

#[test]
fn a_declaration_two_modules_export_is_exported_once() {
    let test = compile(
        &[
            (
                "lib",
                "import { customerPath } from \"./routes\";\n\
                 /** A path. @returns it */\n\
                 export function answer(): string { return customerPath(\"c\"); }\n\
                 export { customerPath } from \"./paths\";\n",
            ),
            ("paths", PATHS),
            (
                "routes",
                "export { customerPath, Builder } from \"./paths\";\n",
            ),
        ],
        PackageSurface::WithTestModules,
    );
    wasmparser::validate(&test.wasm).expect("no duplicate exports");
    let names = export_names(&test.wasm);
    assert!(names.contains(&format!("mod:{PACKAGE}#paths#customerPath")));
}

#[test]
fn a_test_reaches_internal_declarations_through_the_linked_instance() {
    let package = paths_package(PackageSurface::WithTestModules);
    let result = run_test(
        &package,
        r#"
import { customerPath, BASE, counter, route, Route, first, Builder, makeBuilder, Derived } from "../src/paths";
import * as paths from "../src/paths";
import { answer } from "@test/paths";
function main(): string {
  const length = answer();
  const r: Route = route("x");
  const derived = new Derived();
  return [
    customerPath("42"),
    BASE,
    String(length),
    String(counter),
    r.path,
    String(r.depth),
    String(first([3, 4])),
    first(["a"]),
    makeBuilder().add("a").add("b").build(),
    Builder.create().add("z").build() + Builder.separator,
    derived.greet() + derived.name(),
    paths.customerPath("n"),
  ].join(" ");
}
"#,
    );
    // `counter` reads 3: the public `answer`, `customerPath("42")` and `route`
    // all ran in the one package instance the test links against.
    assert_eq!(
        result,
        "/v1/customers/42 /v1 15 3 /v1/customers/x 2 3 a a/b z/ hid /v1/customers/n"
    );
}

/// A front end whose module `more` re-exports everything the package's
/// dependencies declare (`export * from "@test/base"`), each under its
/// declaring package's mangled name, and `double` again as `twice`. The
/// engine's own front end leaves such a re-export out of the module's exports.
struct ReexportingFrontEnd;

impl FrontEnd for ReexportingFrontEnd {
    fn parse_script(&self, source: String, file: FileId) -> Box<dyn submilli_engine::ParsedScript> {
        EngineFrontEnd.parse_script(source, file)
    }

    fn check_package(
        &self,
        request: &PackageRequest<'_>,
    ) -> Result<submilli_engine::CheckedPackage, submilli_engine::CompileError> {
        let mut checked = EngineFrontEnd.check_package(request)?;
        let more = checked
            .typed_ast
            .internal_modules
            .get_mut(&ModulePath::from("more"))
            .expect("module `more`");
        for dependency in request.dependencies {
            more.values.extend(dependency.values.clone());
            more.types.extend(dependency.types.clone());
        }
        let double = more.values["double"].clone();
        more.values.insert("twice".into(), double);
        Ok(checked)
    }
}

/// SUB-2673: a test imports what a non-entry module re-exports from another
/// package. It is the other package's declaration, which this package's Wasm
/// doesn't export.
#[test]
fn a_test_reaches_what_a_module_reexports_from_another_package() {
    let base = compile_as(
        &EngineFrontEnd,
        "@test/base",
        &[(
            "lib",
            r#"
export function double(n: number): number { return n * 2; }
export function first<T>(items: T[]): T { return items[0]; }
export const three: number = 3;
export let count: number = 0;
export function bump(): void { count = count + 1; }
export class Box {
  static made: number = 0;
  static make(): Box { Box.made = Box.made + 1; return new Box(); }
  value: number = 1;
  get(): number { return this.value; }
}
export enum Color { Red, Green }
export interface Point { x: number }
"#,
        )],
        PackageSurface::Public,
        &[],
    );
    let geo = compile_as(
        &ReexportingFrontEnd,
        "@test/geo",
        &[
            (
                "lib",
                "import { own } from \"./more\";\n\
                 export function start(): number { return own() + 3; }\n",
            ),
            ("more", "export function own(): number { return 1; }\n"),
        ],
        PackageSurface::WithTestModules,
        &[&base.declaration],
    );
    let exports = export_names(&geo.wasm);
    assert!(exports.contains("mod:@test/geo#more#own"), "{exports:?}");
    assert!(
        !exports.iter().any(|name| name.contains("@test/base")),
        "{exports:?}"
    );

    let result = run_test_with(
        &[&base],
        &geo,
        r#"
import { double, twice, first, three, count, bump, Box, Color, Point, own } from "../src/more";
import * as more from "../src/more";
import { start } from "@test/geo";
import { double as declared, Box as DeclaredBox } from "@test/base";
class Wide extends Box { get(): number { return this.value + 10; } }
function main(): string {
  bump();
  const point: Point = { x: 5 };
  const value = double;
  const box: DeclaredBox = Box.make();
  return [
    `${double(4)} ${three} ${own()} ${start()}`,
    `${twice(3)} ${more.double(2)} ${[1, 2].map(value).join("")} ${value === declared}`,
    `${count} ${first([7])} ${point.x} ${Color.Green}`,
    `${box.get()} ${Box.made} ${DeclaredBox.made} ${new Wide().get()} ${box instanceof Box}`,
  ].join(" | ");
}
"#,
    );
    assert_eq!(result, "8 3 1 4 | 6 4 24 true | 1 7 5 1 | 1 1 1 11 true");
}

#[test]
fn a_test_may_import_only_its_own_packages_src_modules() {
    let package = paths_package(PackageSurface::WithTestModules);
    let cases = [
        (
            "import { x } from \"../../../other/src/x\";",
            "Cannot find module '../../../other/src/x' or its corresponding type declarations. | \
             import escapes package directory: `../../../other/src/x` climbs above the package root \
             a test may import only its own package's `src/` modules by relative path; import \
             another package by name: `import { … } from \"@org/pkg\"`",
        ),
        (
            "import { y } from \"./helpers\";",
            "Cannot find module './helpers' or its corresponding type declarations. | \
             `./helpers` resolves to `tests/sub/helpers`, outside the package's `src/` move \
             shared code into `src/` (e.g. `../../src/helpers`) or import the other package by name",
        ),
        (
            "import { answer } from \"../../src/lib\";",
            "Cannot find module '../../src/lib' or its corresponding type declarations. | \
             `../../src/lib` is the package's entry module import it by name: `from \"@test/paths\"`",
        ),
        (
            "import { z } from \"../../src/pahts\";",
            "Cannot find module '../../src/pahts' or its corresponding type declarations. | \
             no such module `../../src/pahts` modules in src/: `../../src/paths`",
        ),
        (
            "import { notExported } from \"../../src/paths\";",
            "Module '\"../../src/paths\"' declares 'notExported' locally, but it is not exported. | \
             add `export` to `notExported` \
             in `src/paths`; non-entry exports reach only this package's tests, never programs or \
             `submilli docs`",
        ),
    ];
    for (import, expected) in cases {
        let source = format!("{import}\nfunction main(): void {{}}\n");
        let errors = compile_test(&package, "tests/sub/refusals.test", &source)
            .expect_err("import is refused");
        assert_eq!(errors, [expected], "{import}");
    }

    let errors = compile_test(
        &package,
        "tests/paths.test",
        "import { nothing } from \"../src/paths\";\nfunction main(): void {}\n",
    )
    .expect_err("missing export");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].starts_with(
            "Module '\"../src/paths\"' has no exported member 'nothing'. | exports: `BASE`"
        ),
        "{errors:?}"
    );
}

#[test]
fn a_public_build_gives_tests_no_modules() {
    let package = paths_package(PackageSurface::Public);
    let errors = compile_test(
        &package,
        "tests/paths.test",
        "import { customerPath } from \"../src/paths\";\nfunction main(): void {}\n",
    )
    .expect_err("no test surface");
    assert_eq!(
        errors,
        [
            "Cannot find module '../src/paths' or its corresponding type declarations. | \
          no such module `../src/paths` `src/` has no modules besides the entry module"
        ]
    );
}

#[test]
fn an_ordinary_script_keeps_the_single_file_error() {
    let errors = compile_script(
        "import { customerPath } from \"./paths\";\nfunction main(): void {}\n",
        "main.ts",
        FileId(0),
        &[],
        &[],
    )
    .expect_err("relative import is refused");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0]
            .help
            .iter()
            .any(|help| help.contains("this is a single-file program")),
        "{errors:?}"
    );
}

#[test]
fn check_discipline_sees_a_non_entry_function_as_internal_in_both_builds() {
    let ops = "import { check } from \"submilli:security\";\n\
               export interface Input { channelId: string }\n\
               function post(channelId: string): void {}\n\
               export function guard(input: Input): void {\n\
                 check(\"x/guard\", { channelId: input.channelId });\n\
                 post(input.channelId);\n\
               }\n";
    let lib = "import { guard } from \"./ops\";\n\
               /** Send. @param channelId where to send */\n\
               export function send(channelId: string): void { guard({ channelId }); }\n";
    let entries = [("lib", lib), ("ops", ops)];
    let public = compile(&entries, PackageSurface::Public);
    let test = compile(&entries, PackageSurface::WithTestModules);
    let messages = |package: &CompiledPackage| -> Vec<String> {
        package
            .warnings
            .iter()
            .map(|warning| warning.message.clone())
            .filter(|message| message.contains("check()") && !message.contains("@capability"))
            .collect()
    };
    assert_eq!(
        messages(&public),
        [
            "`check()` is called in `guard`, which is not part of the package's public API",
            "`input.channelId` is read more than once in `guard`, which calls `check()`",
        ]
    );
    assert_eq!(public.warnings, test.warnings);
    assert!(export_names(&test.wasm).contains(&format!("mod:{PACKAGE}#ops#guard")));
}

fn intersection_method_package() -> CompiledPackage {
    let mut package = compile(
        &[(
            "lib",
            r#"
        export interface Numbers { read(value: number): number; }
        export interface Strings { read(value: string): string; }
        export interface Generic { read<T>(value: T): T; }
        export interface OptionalNumbers { read?(value: number): number; }
        export interface OptionalStrings { read?(value: string): string; }
        export interface NumberCall { (value: number): number; }
        export interface StringCall { (value: string): string; }
        export const identity: (value: unknown) => unknown = (value: unknown): unknown => value;
        export class Identity { read<T>(value: T): T { return value; } }
    "#,
        )],
        PackageSurface::Public,
    );
    let reference = |name: &str| {
        submilli_engine::Type::interface_ref(
            submilli_engine::Package(PACKAGE.into()),
            name,
            package.declaration.types[name].mangled_name.clone(),
            vec![],
        )
    };
    let body = submilli_engine::Type::intersection(vec![
        reference("Numbers"),
        reference("Strings"),
        reference("Generic"),
    ]);
    package.declaration.types.insert(
        "Both".into(),
        submilli_engine::TypeSymbol {
            name: "Both".into(),
            mangled_name: submilli_engine::mangle::package_symbol(PACKAGE, "Both"),
            declaration_span: submilli_engine::Span::at(FileId(0)),
            kind: submilli_engine::TypeKind::Alias {
                generics: Default::default(),
                ty: body,
                doc: None,
            },
            type_only: false,
        },
    );
    let body = submilli_engine::Type::intersection(
        ["OptionalNumbers", "OptionalStrings"]
            .into_iter()
            .map(|name| {
                submilli_engine::Type::interface_ref(
                    submilli_engine::Package(PACKAGE.into()),
                    name,
                    package.declaration.types[name].mangled_name.clone(),
                    vec![],
                )
            })
            .collect(),
    );
    package.declaration.types.insert(
        "Maybe".into(),
        submilli_engine::TypeSymbol {
            name: "Maybe".into(),
            mangled_name: submilli_engine::mangle::package_symbol(PACKAGE, "Maybe"),
            declaration_span: submilli_engine::Span::at(FileId(0)),
            kind: submilli_engine::TypeKind::Alias {
                generics: Default::default(),
                ty: body,
                doc: None,
            },
            type_only: false,
        },
    );
    let body = submilli_engine::Type::intersection(
        ["NumberCall", "StringCall"]
            .into_iter()
            .map(|name| {
                submilli_engine::Type::interface_ref(
                    submilli_engine::Package(PACKAGE.into()),
                    name,
                    package.declaration.types[name].mangled_name.clone(),
                    vec![],
                )
            })
            .collect(),
    );
    package.declaration.types.insert(
        "Callable".into(),
        submilli_engine::TypeSymbol {
            name: "Callable".into(),
            mangled_name: submilli_engine::mangle::package_symbol(PACKAGE, "Callable"),
            declaration_span: submilli_engine::Span::at(FileId(0)),
            kind: submilli_engine::TypeKind::Alias {
                generics: Default::default(),
                ty: body,
                doc: None,
            },
            type_only: false,
        },
    );
    // An external front end supplies the overloaded public callable contract;
    // runtime_globals retains the compiled closure's erased physical signature.
    let mut call = match &package.declaration.types["NumberCall"].kind {
        submilli_engine::TypeKind::Interface {
            call: Some(call), ..
        } => call.clone(),
        _ => panic!("callable interface"),
    };
    let submilli_engine::TypeKind::Interface {
        call: Some(string), ..
    } = &package.declaration.types["StringCall"].kind
    else {
        panic!("callable interface");
    };
    call.overloads.push(submilli_engine::MethodOverload {
        generics: string.generics.clone(),
        params: string.params.clone(),
        ret: string.ret.clone(),
        predicate: string.predicate.clone(),
    });
    let mangled = submilli_engine::mangle::package_symbol(PACKAGE, "CallableValue");
    package.declaration.types.insert(
        "CallableValue".into(),
        submilli_engine::TypeSymbol {
            name: "CallableValue".into(),
            mangled_name: mangled.clone(),
            declaration_span: submilli_engine::Span::at(FileId(0)),
            kind: submilli_engine::TypeKind::Interface {
                extends: vec![],
                generics: Default::default(),
                methods: BTreeMap::new(),
                properties: BTreeMap::new(),
                index: None,
                more_indexes: Vec::new(),
                call: Some(call),
                construct: None,
                dispatch: submilli_engine::Dispatch::VTable,
                doc: None,
            },
            type_only: false,
        },
    );
    let submilli_engine::ValueKind::Const { ty, .. } =
        &mut package.declaration.values.get_mut("identity").unwrap().kind
    else {
        panic!("identity closure");
    };
    *ty = submilli_engine::Type::interface_ref(
        submilli_engine::Package(PACKAGE.into()),
        "CallableValue",
        mangled,
        vec![],
    );
    package
}

#[test]
fn intersection_method_overloads_preserve_runtime_values_and_argument_effects() {
    let package = intersection_method_package();
    assert_eq!(
        run_test(
            &package,
            r#"
        import { Both, Maybe, Callable, identity } from "@test/paths";
        interface Child extends Both {}
        interface OptionalChild extends Maybe {}
        interface Calls extends Callable {}
        let count: number = 0;
        function stringArg(): string { count++; return "ok"; }
        function missingReader(): OptionalChild { return {}; }
        function main(): string {
            const fn: Calls = identity;
            const called: string = fn?.("called");
            const direct: number = fn(7);
            assert(called === "called" && direct === 7);
            const missing: OptionalChild = missingReader();
            const absent = missing.read?.(stringArg());
            assert(absent === undefined && count === 0);
            return "ok";
        }
    "#
        ),
        "ok"
    );
}

#[test]
fn generic_method_does_not_satisfy_plain_overloads() {
    // A generic method takes its type arguments by position, so it can't
    // stand for an intersection's non-generic overloads (SUB-2137).
    let package = intersection_method_package();
    let errors = compile_test(
        &package,
        "tests/generic",
        r#"
        import { Both, Identity } from "@test/paths";
        interface Child extends Both {}
        function main(): void { const reader: Child = new Identity(); }
    "#,
    )
    .expect_err("a generic method can't stand for plain overloads");
    assert!(
        errors
            .iter()
            .any(|error| error.contains("Type 'Identity' is not assignable to type 'Child'.")),
        "{errors:?}"
    );
}

#[test]
fn intersection_method_implementation_must_cover_every_overload() {
    let package = intersection_method_package();
    let errors = compile_test(
        &package,
        "tests/missing",
        r#"
        import { Both } from "@test/paths";
        interface Child extends Both {}
        class Bad implements Child { read(value: number): number { return value; } }
        function main(): void {}
    "#,
    )
    .expect_err("one signature does not implement every overload");
    assert!(
        errors.iter().any(|error| error.contains("read")),
        "{errors:?}"
    );
}
