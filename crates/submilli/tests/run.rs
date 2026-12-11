//! End-to-end integration tests for `submilli run`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use interpreter::{ModulePath, PackageSourceModule, compile_package};
use submilli_build::{
    ArtifactMetadata, ArtifactSource, derive_capability_schema,
    write_package_artifact_with_docs_and_sources,
};

fn submilli_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_submilli"))
}

fn write_script(name: &str, source: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("submilli-test-{name}.subm"));
    fs::write(&path, source).expect("write temp script");
    path
}

fn run(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(submilli_bin())
        .args(args)
        .output()
        .expect("invoke submilli")
}

fn run_with_submilli_home(args: &[&std::ffi::OsStr], home: &Path) -> Output {
    Command::new(submilli_bin())
        .args(args)
        .env("SUBMILLI_HOME", home)
        .output()
        .expect("invoke submilli")
}

fn run_script(name: &str, source: &str, extra: &[&str]) -> Output {
    let path = write_script(name, source);
    let mut args: Vec<&std::ffi::OsStr> = Vec::new();
    args.push(std::ffi::OsStr::new("run"));
    for arg in extra {
        args.push(std::ffi::OsStr::new(*arg));
    }
    args.push(path.as_os_str());
    run(&args)
}

fn stdout(out: &Output) -> &str {
    std::str::from_utf8(&out.stdout).expect("stdout utf-8")
}

fn stderr(out: &Output) -> &str {
    std::str::from_utf8(&out.stderr).expect("stderr utf-8")
}

fn write_blueprint(path: &Path, source: &str) {
    fs::write(path, source).expect("write blueprint");
}

#[test]
fn git_identity_and_permissions_use_cli_variable_bindings() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let script = tmp.path().join("git.ts");
    fs::write(
        &script,
        r#"import { Repository } from "submilli:git";
import { writeText } from "submilli:fs";
function main(): string {
    const repo = Repository.init("/repo", { branch: "main" });
    writeText("/repo/note.txt", "hello");
    repo.add(["note.txt"]);
    repo.commit("CLI variables");
    const author = repo.log().commits[0];
    return author.authorName + " <" + author.authorEmail + ">";
}"#,
    )
    .expect("write script");
    let blueprint = tmp.path().join("blueprint.yaml");
    write_blueprint(
        &blueprint,
        r#"name: git-cli
variables:
  author: { default: Default Author }
  branch: { required: true }
git:
  identity:
    name: '${vars.author}'
    email: cli@example.com
permissions:
  main:
    - { capability: git.init, action: allow }
    - { capability: git.write, action: allow }
    - { capability: git.read, action: allow }
    - { capability: fs.write, action: allow }
    - capability: git.commit
      action: allow
      filter: branch == ${vars.branch}
"#,
    );
    let out = run_with_submilli_home(
        &[
            "run".as_ref(),
            "--blueprint".as_ref(),
            blueprint.as_os_str(),
            "--var".as_ref(),
            "author=CLI Author".as_ref(),
            "--var".as_ref(),
            "branch=main".as_ref(),
            script.as_os_str(),
        ],
        tmp.path(),
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "CLI Author <cli@example.com>\n");
}

fn write_pied_piper_util_package(home: &Path) {
    write_pied_piper_util_package_with_source(
        home,
        "export function answer(): number { return 41; }\nexport function plusOne(n: number): number { return n + 1; }\nexport function explode(): void { assert(false, \"pkg boom\"); }",
    );
}

fn write_pied_piper_util_package_with_source(home: &Path, source: &str) {
    let package = compile_package(
        "@pied-piper/util",
        ModulePath::from("lib"),
        &[PackageSourceModule {
            path: ModulePath::from("lib"),
            source,
        }],
        &[],
    )
    .expect("compile synthetic package");
    let dir = home.join("packages").join("@pied-piper").join("util");
    write_package_artifact_with_docs_and_sources(
        &dir,
        &package.wasm,
        &package.type_info,
        &derive_capability_schema(&package.declaration, &[], &package.required_capabilities),
        &package.declaration,
        &ArtifactMetadata::new("@pied-piper/util", "0.0.0-test", Vec::new()),
        "",
        &[ArtifactSource {
            path: ModulePath::from("lib"),
            text: source.to_string(),
        }],
    )
    .expect("write package artifact");
}

#[test]
fn string_return_with_console() {
    let out = run_script(
        "string_return_with_console",
        r#"function main(): string { console.log("hi"); return "ok"; }"#,
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    // A `string` return prints verbatim — no JSON quoting.
    assert_eq!(stdout(&out), "ok\n");
    assert_eq!(stderr(&out), "hi\n");
}

#[test]
fn number_return() {
    let out = run_script(
        "number_return",
        "function main(): number { return 42; }",
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "42\n");
    assert_eq!(stderr(&out), "");
}

#[test]
fn missing_import_hints_use_project_packages_and_the_imports_run() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_pied_piper_util_package_with_source(
        tmp.path(),
        "export interface Contact { name: string; } export function answer(): number { return 42; }",
    );
    fs::write(
        tmp.path().join("submilli.toml"),
        "[dependencies]\n\"@pied-piper/util\" = \"0.0.0-test\"\n[[package]]\nname = \"@test/app\"\nversion = \"1.0.0\"\ndescription = \"Import hint test\"\n",
    )
    .unwrap();
    fs::create_dir(tmp.path().join("src")).unwrap();
    fs::write(
        tmp.path().join("src/lib.ts"),
        "export function main(): void {}",
    )
    .unwrap();
    let script = tmp.path().join("consumer.ts");
    for (source, hint, expected) in [
        (
            "function main(): number { return answer(); }",
            "import { answer } from \"@pied-piper/util\";",
            "42\n",
        ),
        (
            "function main(): number { return util.answer(); }",
            "import util from \"@pied-piper/util\";",
            "42\n",
        ),
        (
            "function main(): number { const contacts: Contact[] = []; return contacts.length; }",
            "import { Contact } from \"@pied-piper/util\";",
            "0\n",
        ),
    ] {
        fs::write(&script, source).unwrap();
        let invoke = || {
            Command::new(submilli_bin())
                .current_dir(tmp.path())
                .env("SUBMILLI_HOME", tmp.path())
                .arg("run")
                .arg(&script)
                .output()
                .unwrap()
        };
        let out = invoke();
        assert!(!out.status.success());
        assert!(stderr(&out).contains(hint), "{}", stderr(&out));
        fs::write(&script, format!("{hint}\n{source}")).unwrap();
        let out = invoke();
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(stdout(&out), expected);
    }
    let manifest_path = tmp.path().join("submilli.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    fs::write(&manifest_path, manifest.replace("0.0.0-test", "9.9.9")).unwrap();
    fs::write(
        &script,
        "import { answer } from \"@pied-piper/util\"; function main(): number { return answer(); }",
    )
    .unwrap();
    let out = Command::new(submilli_bin())
        .current_dir(tmp.path())
        .env("SUBMILLI_HOME", tmp.path())
        .arg("run")
        .arg(&script)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("submilli.toml requires 9.9.9"),
        "{}",
        stderr(&out)
    );
    assert!(stdout(&out).is_empty());
    // The same installed package is no longer a candidate outside the project.
    fs::remove_file(tmp.path().join("submilli.toml")).unwrap();
    fs::write(&script, "function main(): number { return answer(); }").unwrap();
    let out = Command::new(submilli_bin())
        .current_dir(tmp.path())
        .env("SUBMILLI_HOME", tmp.path())
        .arg("run")
        .arg(&script)
        .output()
        .unwrap();
    assert!(
        !stderr(&out).contains("@pied-piper/util"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn blueprint_package_dependency_runs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_pied_piper_util_package(tmp.path());
    let script = tmp.path().join("consumer.subm");
    fs::write(
        &script,
        r#"
            import { answer, plusOne } from "@pied-piper/util";
            function main(): number { return plusOne(answer()); }
        "#,
    )
    .expect("write script");
    let blueprint = tmp.path().join("blueprint.yaml");
    write_blueprint(
        &blueprint,
        "name: package-test\npackages:\n  - \"@pied-piper/util\"\n",
    );

    let out = run_with_submilli_home(
        &[
            std::ffi::OsStr::new("run"),
            script.as_os_str(),
            std::ffi::OsStr::new("--blueprint"),
            blueprint.as_os_str(),
        ],
        tmp.path(),
    );

    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "42\n");
}

#[test]
fn blueprint_transitive_ancestor_is_available_but_not_importable() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = compile_package(
        "@pied-piper/base", ModulePath::from("lib"),
        &[PackageSourceModule { path: ModulePath::from("lib"), source:
            "export class Top { static readonly F: (n: number) => number = (n: number): number => n + 1; }" }], &[],
    ).expect("compile base");
    let mid = compile_package(
        "@pied-piper/mid",
        ModulePath::from("lib"),
        &[PackageSourceModule {
            path: ModulePath::from("lib"),
            source: "import { Top } from \"@pied-piper/base\"; export class Mid extends Top {}",
        }],
        &[&base.declaration],
    )
    .expect("compile mid");
    for (name, package, dependencies) in [
        ("base", &base, Vec::new()),
        (
            "mid",
            &mid,
            vec![submilli_build::ArtifactDependency::new(
                "@pied-piper/base",
                "0.0.0-test",
            )],
        ),
    ] {
        write_package_artifact_with_docs_and_sources(
            tmp.path().join("packages/@pied-piper").join(name),
            &package.wasm,
            &package.type_info,
            &derive_capability_schema(&package.declaration, &[], &package.required_capabilities),
            &package.declaration,
            &ArtifactMetadata::new(format!("@pied-piper/{name}"), "0.0.0-test", dependencies),
            "",
            &[],
        )
        .expect("write artifact");
    }
    let blueprint = tmp.path().join("blueprint.yaml");
    write_blueprint(
        &blueprint,
        "name: transitive-test\npackages:\n  - \"@pied-piper/mid\"\n",
    );
    let script = tmp.path().join("consumer.ts");
    fs::write(
        &script,
        r#"
        import { Mid } from "@pied-piper/mid";
        class Local extends Mid {}
        function main(): number {
            assert(new Local() instanceof Mid, "subclass");
            return Mid.F(1);
        }
    "#,
    )
    .expect("write script");
    let args = [
        "run".as_ref(),
        script.as_os_str(),
        "--blueprint".as_ref(),
        blueprint.as_os_str(),
    ];
    let out = run_with_submilli_home(&args, tmp.path());
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "2\n");
    fs::write(
        &script,
        r#"
        import { Top } from "@pied-piper/base";
        function main(): number { return Top.F(1); }
    "#,
    )
    .expect("write forbidden import");
    let out = run_with_submilli_home(&args, tmp.path());
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("package `@pied-piper/base` is not a dependency"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn package_error_renders_package_source_context() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_pied_piper_util_package(tmp.path());
    let script = tmp.path().join("package-error.subm");
    fs::write(
        &script,
        r#"
            import { explode } from "@pied-piper/util";
            function main(): void { explode(); }
        "#,
    )
    .expect("write script");
    let blueprint = tmp.path().join("blueprint.yaml");
    write_blueprint(
        &blueprint,
        "name: package-test\npackages:\n  - \"@pied-piper/util\"\n",
    );

    let out = run_with_submilli_home(
        &[
            std::ffi::OsStr::new("run"),
            script.as_os_str(),
            std::ffi::OsStr::new("--blueprint"),
            blueprint.as_os_str(),
        ],
        tmp.path(),
    );

    assert!(!out.status.success(), "stdout: {}", stdout(&out));
    let err = stderr(&out);
    assert!(err.contains("error: Error: pkg boom"), "stderr: {err}");
    assert!(
        err.contains("(@pied-piper/util/lib:"),
        "missing package frame in {err}"
    );
    assert!(
        err.contains("export function explode(): void"),
        "missing package source in {err}",
    );
    assert!(err.contains("^"), "missing caret in {err}");
}

#[test]
fn package_in_store_but_omitted_from_blueprint_is_not_importable() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_pied_piper_util_package(tmp.path());
    let script = tmp.path().join("consumer-missing-blueprint.subm");
    fs::write(
        &script,
        r#"
            import { answer } from "@pied-piper/util";
            function main(): number { return answer(); }
        "#,
    )
    .expect("write script");
    let blueprint = tmp.path().join("blueprint.yaml");
    write_blueprint(&blueprint, "name: package-test\n");

    let out = run_with_submilli_home(
        &[
            std::ffi::OsStr::new("run"),
            script.as_os_str(),
            std::ffi::OsStr::new("--blueprint"),
            blueprint.as_os_str(),
        ],
        tmp.path(),
    );

    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("package `@pied-piper/util` not found"),
        "stderr: {}",
        stderr(&out)
    );
}

#[test]
fn boolean_return() {
    let out = run_script(
        "boolean_return",
        "function main(): boolean { return false; }",
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "false\n");
}

#[test]
fn void_main_no_stdout() {
    let out = run_script(
        "void_main_no_stdout",
        r#"function main(): void { console.log("done"); }"#,
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stdout(&out), "");
    assert_eq!(stderr(&out), "done\n");
}

#[test]
fn compile_error_to_stderr() {
    let out = run_script(
        "compile_error",
        r#"function main(): number { return "x"; }"#,
        &[],
    );
    assert!(!out.status.success());
    assert_eq!(stdout(&out), "");
    let err = stderr(&out);
    assert!(err.contains("error:"), "missing `error:` in {err}");
    assert!(err.contains("^"), "missing caret in {err}");
}

#[test]
fn failed_assert_renders_backtrace() {
    let out = run_script(
        "assert_backtrace",
        r#"function main(): void { assert(false, "boom"); }"#,
        &[],
    );
    assert!(!out.status.success());
    assert_eq!(stdout(&out), "");
    let err = stderr(&out);
    assert!(
        err.contains("error: Error: boom"),
        "missing thrown message in {err}",
    );
    assert!(
        err.contains("thrown here"),
        "missing throw-site label in {err}",
    );
    assert!(err.contains("at main"), "missing frame header in {err}");
}

#[test]
fn timeout_interrupts_infinite_loop() {
    let out = run_script(
        "timeout_loop",
        "function main(): void { while (true) { } }",
        // u64::MAX fuel so the loop outlives the 50 ms watchdog rather than hitting OutOfFuel first.
        &["--timeout", "50", "--fuel", "18446744073709551615"],
    );
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("timeout exceeded"),
        "missing timeout label in {err}",
    );
}

/// Top-level statements run while the module is instantiated, before `main`.
/// A limit they reach is reported as the same limit reached in `main` is.
#[test]
fn a_limit_reached_by_top_level_statements_is_named() {
    const SPIN: &str = "let total = 0;\n\
        while (true) { total = total + 1; }\n\
        function main(): number { return total; }";
    // 2^26 code units = 128 MB, against the CLI's fixed 50 MB.
    const ALLOCATE: &str = "let s = \"x\";\n\
        for (let i = 0; i < 26; i++) { s = s + s; }\n\
        function main(): number { return s.length; }";
    let unbounded_fuel = "18446744073709551615";
    let cases: [(&str, &str, &[&str], &str); 3] = [
        (
            "top_level_fuel",
            SPIN,
            &["--fuel", "100000"],
            "error: fuel exhausted",
        ),
        ("top_level_memory", ALLOCATE, &[], "error: memory exhausted"),
        (
            "top_level_timeout",
            SPIN,
            &["--timeout", "50", "--fuel", unbounded_fuel],
            "error: timeout exceeded",
        ),
    ];
    for (name, source, flags, expected) in cases {
        let out = run_script(name, source, flags);
        assert!(!out.status.success(), "{name} should fail");
        let err = stderr(&out);
        assert!(
            err.contains(expected),
            "{name}: expected `{expected}`, got: {err}"
        );
    }
}

#[test]
fn a_top_level_throw_keeps_its_message_and_earlier_output() {
    let out = run_script(
        "top_level_throw",
        "const limits: number[] = [1];\n\
         console.log(\"before the throw\");\n\
         if (limits.length === 1) { throw new RangeError(\"refused at the top level\"); }\n\
         function main(): number { return 1; }",
        &[],
    );
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.starts_with("before the throw\nerror: RangeError: refused at the top level\n"),
        "got: {err}"
    );
}

/// A failure raised by a top-level statement points at that statement, as one
/// raised in `main` points at its line.
#[test]
fn a_top_level_failure_renders_the_statement_that_raised_it() {
    const SPIN: &str = "let total = 0;\n\
        while (true) { total = total + 1; }\n\
        function main(): number { return total; }";
    let unbounded_fuel = "18446744073709551615";
    let cases: [(&str, &str, &[&str], &str, &str); 4] = [
        (
            "top_level_throw_frame",
            "const limits: number[] = [1];\n\
             if (limits.length === 1) { throw new RangeError(\"refused\"); }\n\
             function main(): number { return 1; }",
            &[],
            "[thrown here]",
            "2 | if (limits.length === 1) { throw new RangeError(\"refused\"); }\n  |",
        ),
        (
            "top_level_assert_frame",
            "const n: number = 2;\n\
             assert(n === 3, \"n is three\");\n\
             function main(): number { return n; }",
            &[],
            "[thrown here]",
            "2 | assert(n === 3, \"n is three\");\n  |",
        ),
        (
            "top_level_fuel_frame",
            SPIN,
            &["--fuel", "100000"],
            "[fuel exhausted]",
            "2 | while (true) { total = total + 1; }\n  |",
        ),
        (
            "top_level_timeout_frame",
            SPIN,
            &["--timeout", "50", "--fuel", unbounded_fuel],
            "[timeout exceeded]",
            "2 | while (true) { total = total + 1; }\n  |",
        ),
    ];
    for (name, source, flags, label, context) in cases {
        let out = run_script(name, source, flags);
        assert!(!out.status.success(), "{name} should fail");
        let err = stderr(&out);
        assert!(
            err.contains("\n  at <top level> (") && err.contains(&format!("{name}.subm:2:")),
            "{name}: expected a top-level frame on line 2, got: {err}"
        );
        assert!(
            err.contains(label),
            "{name}: expected `{label}`, got: {err}"
        );
        assert!(
            err.contains(context),
            "{name}: expected the statement and a caret, got: {err}"
        );
    }
}

/// A package's top-level statements run when it is installed, before the
/// program's. The deadline bounds them, and their failure points at the
/// package's statement.
#[test]
fn a_package_top_level_failure_renders_the_packages_statement() {
    // Seconds of spinning: well past the 200 ms deadline, yet a run the
    // deadline does not bound still ends (out of fuel) instead of hanging.
    let fuel_past_the_deadline = "100000000";
    let cases: [(&str, &[&str], &str, &str); 2] = [
        (
            "const table: number[] = [1];\nconst picked: number = table[7];\nexport function answer(): number { return picked; }",
            &[],
            "error: package `@pied-piper/util` failed to initialize: MissingValueError: index 7 is out of range for `table` (length 1); use `table[7] ?? …` or `table.at(7)`\n  at <top level> (@pied-piper/util/lib:2:",
            "2 | const picked: number = table[7];\n  |",
        ),
        (
            "let spins = 0;\nwhile (true) { spins = spins + 1; }\nexport function answer(): number { return spins; }",
            &["--timeout", "200", "--fuel", fuel_past_the_deadline],
            "error: timeout exceeded\n  at <top level> (@pied-piper/util/lib:2:",
            "2 | while (true) { spins = spins + 1; }\n  |",
        ),
    ];
    for (package_source, flags, header, context) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_pied_piper_util_package_with_source(tmp.path(), package_source);
        let script = tmp.path().join("consumer.subm");
        fs::write(
            &script,
            "import { answer } from \"@pied-piper/util\";\nfunction main(): number { return answer(); }",
        )
        .expect("write script");
        let blueprint = tmp.path().join("blueprint.yaml");
        write_blueprint(
            &blueprint,
            "name: package-test\npackages:\n  - \"@pied-piper/util\"\n",
        );
        let mut args: Vec<&std::ffi::OsStr> = vec!["run".as_ref()];
        args.extend(flags.iter().map(std::ffi::OsStr::new));
        args.extend([
            script.as_os_str(),
            "--blueprint".as_ref(),
            blueprint.as_os_str(),
        ]);

        let out = run_with_submilli_home(&args, tmp.path());
        assert!(!out.status.success(), "stdout: {}", stdout(&out));
        let err = stderr(&out);
        assert!(err.contains(header), "expected `{header}`, got: {err}");
        assert!(err.contains(context), "expected the statement, got: {err}");
    }
}

#[test]
fn reaching_the_memory_limit_ends_the_run_past_a_catch() {
    // 2^26 code units = 128 MB, against the CLI's fixed 50 MB.
    let out = run_script(
        "memory_exhausted",
        r#"function main(): string {
            let s = "x";
            try {
                for (let i = 0; i < 26; i++) { s = s + s; }
            } catch (e) {
                return "caught";
            }
            return "done";
        }"#,
        &[],
    );
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("error: memory exhausted"),
        "expected memory exhaustion in stderr, got: {err}"
    );
}

#[test]
fn boolean_to_string_method_call() {
    let out = run_script(
        "sub71_bool_to_string",
        "function main(): void { console.log(true.toString()); }",
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "true\n");
}

#[test]
#[allow(non_snake_case)]
fn boolean_to_string_via_String_alias() {
    let out = run_script(
        "sub71_bool_String_alias",
        "function main(): void { console.log(String(false)); }",
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "false\n");
}

#[test]
fn string_to_string_is_identity() {
    let out = run_script(
        "sub71_string_identity",
        r#"function main(): void { console.log("hi".toString()); }"#,
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "hi\n");
}

#[test]
fn array_of_numbers_to_string_joins_with_comma() {
    let out = run_script(
        "sub71_array_numbers_to_string",
        "function main(): void { console.log([1, 2, 3].toString()); }",
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "1,2,3\n");
}

#[test]
fn array_of_booleans_to_string_dispatches_per_element() {
    let out = run_script(
        "sub71_array_bools_to_string",
        "function main(): void { console.log([true, false].toString()); }",
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "true,false\n");
}

#[test]
fn empty_array_to_string_is_empty() {
    let out = run_script(
        "sub71_empty_array",
        r#"function main(): void { let xs: number[] = []; console.log("[" + xs.toString() + "]"); }"#,
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "[]\n");
}

#[test]
fn array_join_with_custom_separator() {
    let out = run_script(
        "sub71_array_join",
        r#"function main(): void { console.log([1, 2, 3].join("-")); }"#,
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "1-2-3\n");
}

#[test]
fn object_to_string_returns_object_object() {
    let out = run_script(
        "sub71_object_to_string",
        "function main(): void { console.log({ a: 1, b: 2 }.toString()); }",
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "[object Object]\n");
}

#[test]
#[allow(non_snake_case)]
fn object_to_string_via_String_alias() {
    let out = run_script(
        "sub71_object_String_alias",
        r#"function main(): void { let o = { x: 1 }; console.log(String(o)); }"#,
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "[object Object]\n");
}

#[test]
fn nested_array_to_string_dispatches_recursively() {
    let out = run_script(
        "sub71_nested_array",
        "function main(): void { console.log([[1, 2], [3]].toString()); }",
        &[],
    );
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    assert_eq!(stderr(&out), "1,2,3\n");
}

#[test]
fn to_string_field_signature_enforced() {
    let out = run_script(
        "sub136_tostring_signature",
        r#"function main(): void { let o = { toString: 1 }; console.log("ok"); }"#,
        &[],
    );
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("field `toString` must have type `() => string`"),
        "missing toString signature diagnostic in {err}",
    );
}

#[test]
fn to_string_on_null_diagnoses_narrow_first() {
    let out = run_script(
        "sub71_null_narrow_first",
        "function main(): void { let n = null; n.toString(); }",
        &[],
    );
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("narrow to a non-null type first"),
        "missing narrow-first diagnostic in {err}",
    );
}

#[test]
fn help_lists_run_subcommand() {
    let out = run(&[std::ffi::OsStr::new("--help")]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("run"), "help missing run: {text}");
}

#[test]
fn run_help_lists_flags() {
    let out = run(&[std::ffi::OsStr::new("run"), std::ffi::OsStr::new("--help")]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    for flag in ["--fuel", "--max-stack", "--timeout"] {
        assert!(text.contains(flag), "help missing {flag}: {text}");
    }
}

#[test]
fn report_is_opt_in_and_keeps_the_result_on_stdout() {
    let source = "function main(): number { return 42; }";
    let plain = run_script("usage-plain", source, &[]);
    assert!(plain.status.success());
    assert_eq!(stdout(&plain), "42\n");
    assert!(!stderr(&plain).contains("fuel:"));
    let reported = run_script("usage-report", source, &["--report"]);
    assert!(reported.status.success(), "{}", stderr(&reported));
    assert_eq!(stdout(&reported), "42\n");
    let line = stderr(&reported);
    assert!(line.starts_with("fuel: "), "{line}");
    let (total, split) = line
        .trim_start_matches("fuel: ")
        .split_once(" (wasm ")
        .unwrap();
    let (wasm, rest) = split.split_once(", host ").unwrap();
    let (host, _) = rest.split_once(')').unwrap();
    let number = |grouped: &str| -> u64 { grouped.replace(',', "").parse().unwrap() };
    assert_eq!(number(total), number(wasm) + number(host), "{line}");
    assert!(number(wasm) > 0, "{line}");
    assert!(line.contains("memory peak:"), "{line}");
    assert!(line.contains(" ms (compile "), "{line}");
    assert!(line.contains(" ms, run "), "{line}");
}

/// The host fuel a program reports under `--report`.
fn host_fuel(name: &str, source: &str) -> u64 {
    let out = run_script(name, source, &["--report"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let line = stderr(&out);
    let (_, rest) = line.split_once(", host ").unwrap();
    let (host, _) = rest.split_once(')').unwrap();
    host.replace(',', "").parse().unwrap()
}

#[test]
fn each_host_call_is_charged_its_flat_cost() {
    use interpreter::runtime::fuel::CALL;
    const N: u64 = 10_000;
    // The same loop, once in Wasm alone and once calling a host function
    // that marshals nothing, so the difference is the flat charge per call.
    let plain = host_fuel(
        "usage-plain-loop",
        "function main(): number {
            let sum = 0;
            for (let i = 0; i < 10000; i++) { sum += i; }
            return sum;
        }",
    );
    let calling = host_fuel(
        "usage-calling-loop",
        "function main(): number {
            let sum = 0;
            for (let i = 0; i < 10000; i++) { sum += Math.abs(i); }
            return sum;
        }",
    );
    assert_eq!(calling - plain, N * CALL);
}

#[test]
fn accessors_do_not_pay_for_the_whole_receiver() {
    use interpreter::runtime::fuel::CALL;
    const N: u64 = 10_000;
    if !nightly_only_requested() {
        eprintln!("accessor fuel accounting: skipped; set SUBMILLI_TEST_NIGHTLY_ONLY=1 to run");
        return;
    }
    // Each loop reads one unit, element or length from a large receiver; if
    // an accessor copied the receiver first, the copy would show as fuel far
    // above the flat charge per call.
    let plain = host_fuel(
        "usage-accessor-plain",
        "function main(): number {
            const s = \"x\".repeat(100000);
            const a: number[] = [];
            for (let i = 0; i < 10000; i++) { a.push(i); }
            const b = Uint8Array.alloc(100000);
            let sum = 0;
            for (let i = 0; i < 10000; i++) { sum += i; }
            // One digit out, whatever the loop summed, so the result's own
            // marshalling costs the same in every case.
            return (sum + s.length + a.length + b.length) % 10;
        }",
    );
    // One case per accessor path.
    let cases = [
        ("usage-char-at", "sum += s.charAt(i).length;"),
        (
            "usage-string-at",
            "if (s.at(i) !== undefined) { sum += 1; }",
        ),
        ("usage-char-code-at", "sum += s.charCodeAt(i);"),
        ("usage-code-point-at", "sum += s.codePointAt(i) ?? 0;"),
        ("usage-string-slice", "sum += s.slice(i, i + 1).length;"),
        ("usage-substring", "sum += s.substring(i, i + 1).length;"),
        (
            "usage-starts-with",
            "if (s.startsWith(\"x\", i)) { sum += 1; }",
        ),
        (
            "usage-ends-with",
            "if (s.endsWith(\"x\", i + 1)) { sum += 1; }",
        ),
        (
            "usage-array-at",
            "const v = a.at(i); if (v !== undefined) { sum += v; }",
        ),
        (
            "usage-array-pop",
            "const v = a.pop(); if (v !== undefined) { sum += v; }",
        ),
        ("usage-array-slice", "sum += a.slice(i, i + 1).length;"),
        ("usage-bytes-length", "sum += b.length;"),
        (
            "usage-bytes-at",
            "const v = b.at(i); if (v !== undefined) { sum += v; }",
        ),
        ("usage-bytes-slice", "sum += b.slice(i, i + 1).length;"),
    ];
    for (name, body) in cases {
        let source = format!(
            "function main(): number {{
                const s = \"x\".repeat(100000);
                const a: number[] = [];
                for (let i = 0; i < 10000; i++) {{ a.push(i); }}
                const b = Uint8Array.alloc(100000);
                let sum = 0;
                for (let i = 0; i < 10000; i++) {{ {body} }}
                return (sum + s.length + a.length + b.length) % 10;
            }}"
        );
        let extra = host_fuel(name, &source) - plain;
        // At least the call itself; at most that, the copy of a one-unit
        // result, and the unboxing of a nullable result or the building of a
        // one-element array, each one more host call. A copied receiver would
        // add ELEM(10,000) or COPY(100,000) per iteration on top.
        assert!(
            (N * CALL..=3 * N * CALL + 8 * CALL).contains(&extra),
            "{body}: {extra}"
        );
    }
    for n in [128_u64, 256] {
        let setup = "const z = Temporal.ZonedDateTime.from(\"2024-03-09T12:00:00-05:00[America/New_York]\");";
        let baseline = host_fuel(
            &format!("usage-zone-getter-{n}-base"),
            &format!("function main(): number {{ {setup} return 0; }}"),
        );
        let actual = host_fuel(
            &format!("usage-zone-getter-{n}"),
            &format!(
                "function main(): number {{ {setup} for (let i=0; i<{n}; i++) {{ const day = z.daysInWeek; }} return 0; }}"
            ),
        ) - baseline;
        eprintln!("zone getter {n}: {actual}");
        assert_eq!(actual, n * CALL);
        let old = if n == 128 { 29_952 } else { 59_904 };
        assert!(actual < old / 2);
    }
}

#[test]
fn operations_charge_for_the_input_they_process() {
    use interpreter::runtime::fuel::{
        CALL, COPY, ELEM, IO, PARSE, REGEX, SCAN, SYSCALL, TZ, sort_cost,
    };
    if !nightly_only_requested() {
        eprintln!("operation fuel accounting: skipped; set SUBMILLI_TEST_NIGHTLY_ONLY=1 to run");
        return;
    }
    // Each case builds a large input (the baseline) and then runs one
    // operation over it; the host fuel the operation adds must cover at
    // least its class charge for that input. The floors include what the
    // operation's own callbacks and allocations cost, so that dropping the
    // class charge itself would fall short.
    let text_input = "const s = \"x\".repeat(100000);";
    let json_input = "const s = \"[\" + \"1,\".repeat(50000) + \"1]\";";
    let sort_input = "const a: number[] = []; for (let i = 0; i < 8192; i++) { a.push(8192 - i); }";
    // Bottom-up merge sort of a descending power-of-two array: n/2 * log2(n)
    // comparisons, each one callback.
    let sort_comparisons: u64 = 8192 / 2 * 13;
    let cases = [
        (
            "regex",
            text_input,
            "return /y/.test(s) ? 1 : s.length % 10;",
            REGEX.cost(100_000),
        ),
        (
            "json-parse",
            json_input,
            "return JSON.parse(s) === null ? 0 : s.length % 10;",
            PARSE.cost(2 * 50_000 + 2) + ELEM.cost(50_001),
        ),
        (
            "sort",
            sort_input,
            "a.sort((x: number, y: number) => x - y); return a[0] % 10;",
            sort_cost(8192) + sort_comparisons * CALL,
        ),
        (
            "upper",
            text_input,
            "return s.toUpperCase().length % 10;",
            SCAN.cost(100_000),
        ),
    ];
    for (name, input, operation, floor) in cases {
        let baseline = host_fuel(
            &format!("usage-{name}-baseline"),
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        let with_operation = host_fuel(
            &format!("usage-{name}"),
            &format!("function main(): number {{ {input} {operation} }}"),
        );
        let added = with_operation - baseline;
        assert!(added >= floor, "{name}: {added} < {floor}");
    }

    // Measured on commit 12, before the UTF-16 shared serializer and token
    // formatter: these assertions reject the old charges as well as regressions.
    for (name, operation, old) in [
        ("json-bare", "JSON.stringify(s);", [53267_u64, 106515]),
        ("json-typed", "JSON.stringify({text:s});", [36963, 73827]),
        (
            "json-pretty",
            "JSON.stringify({text:s},null,2);",
            [172244, 344276],
        ),
        (
            "json-indent",
            "JSON.stringify({text:\"x\"},null,s);",
            [18665, 37097],
        ),
    ] {
        let mut measured = Vec::new();
        for (index, count) in [16384_u64, 32768].into_iter().enumerate() {
            let input = format!("const s=\"x\".repeat({count});");
            let baseline = host_fuel(
                name,
                &format!("function main(): number {{ {input} return 0; }}"),
            );
            let actual = host_fuel(
                name,
                &format!("function main(): number {{ {input} {operation} return 0; }}"),
            ) - baseline;
            eprintln!("{name} {count}: {actual}");
            assert!(
                actual * 10 < old[index] * 9,
                "{name}: {actual} versus old {}",
                old[index]
            );
            measured.push(actual);
        }
        assert!(measured[1] <= measured[0] * 22 / 10, "{name}: {measured:?}");
        if name == "json-indent" {
            assert_eq!(measured[0], measured[1]);
        }
    }

    let mut unicode_exec = Vec::new();
    for count in [128_u64, 256] {
        let input = format!("const s=\"éx\".repeat({count}); const r=/x/g;");
        let baseline = host_fuel(
            "unicode-exec-base",
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        let actual = host_fuel(
            "unicode-exec",
            &format!(
                "function main(): number {{ {input} for(let i=0;i<{count};i++) {{ r.exec(s); }} return 0; }}"
            ),
        ) - baseline;
        // UTF-16/UTF-8 offsets are built and charged once, then looked up in
        // constant time. Old decoding ran on every call, giving this exact cost.
        let per_call = CALL + REGEX.cost(3) + SCAN.cost(1) + COPY.cost(1);
        let old = count * (COPY.cost(2 * count) + SCAN.cost(2 * count) + per_call);
        // Each result array includes the full match, even without captures.
        let expected = COPY.cost(2 * count)
            + SCAN.cost(2 * count)
            + ELEM.cost(5 * count + 2)
            + count * (per_call + ELEM.cost(1));
        assert_eq!(actual, expected);
        assert!(actual < old / 2, "unicode exec: {actual} versus old {old}");
        unicode_exec.push(actual);
    }
    assert!(
        unicode_exec[1] <= unicode_exec[0] * 21 / 10,
        "unicode exec: {unicode_exec:?}"
    );

    for (name, operation) in [
        (
            "replace-literal",
            "return s.replaceAll(\"a\", \"bb\").length % 10;",
        ),
        (
            "replace-regex",
            "return s.replaceAll(/a/g, \"bb\").length % 10;",
        ),
        ("split-literal", "return s.split(\",\").length % 10;"),
        ("split-regex", "return s.split(/,/).length % 10;"),
    ] {
        let mut costs = Vec::new();
        for count in [128, 256] {
            let setup = format!("const s=\"a,\".repeat({count});");
            let baseline = host_fuel(
                "incremental-output-baseline",
                &format!("function main():number{{ {setup} return 0; }}"),
            );
            let actual = host_fuel(
                name,
                &format!("function main():number{{ {setup} {operation} }}"),
            ) - baseline;
            let old_literal = CALL
                + COPY.cost((2 * count) as u64)
                + COPY.cost(1)
                + COPY.cost(2)
                + SCAN.cost((2 * count + 1) as u64)
                + COPY.cost((3 * count) as u64);
            if name == "replace-literal" {
                assert!(actual >= old_literal + SCAN.cost((2 * count) as u64));
            }
            if name == "split-literal" {
                let old = CALL
                    + COPY.cost((2 * count) as u64)
                    + COPY.cost(1)
                    + SCAN.cost((2 * count + 1) as u64)
                    + count as u64 * COPY.cost(1)
                    + ELEM.cost((count + 1) as u64);
                assert_eq!(
                    actual, old,
                    "split preserves its charge while moving admission into the loop"
                );
            }
            eprintln!("{name} {count}: {actual}");
            costs.push(actual);
        }
        assert!(costs[1] > costs[0]);
        assert!(costs[1] < costs[0] * 5 / 2);
    }
    let stopped = run_script(
        "bounded-prefix-replacement",
        "function main():number{ const s=\"a\".repeat(8192); try { s.replaceAll(\"a\", \"$`$'\"); } catch(e) { return 7; } return 0; }",
        &["--fuel", "200000", "--timeout", "2000"],
    );
    assert!(!stopped.status.success());
    assert!(
        stderr(&stopped).contains("fuel exhausted"),
        "{}",
        stderr(&stopped)
    );

    for count in [128, 256] {
        let loop_body = "let sum=0; for(const value of it){ sum+=value; } return sum % 10;";
        let loop_cost = |name: &str, setup: &str| {
            let baseline = host_fuel(
                "iterator-baseline",
                &format!("function main():number{{ {setup} return 0; }}"),
            );
            host_fuel(
                name,
                &format!("function main():number{{ {setup} {loop_body} }}"),
            ) - baseline
        };
        let actual = loop_cost(
            "iterator-results",
            &format!(
                "const values:number[]=[]; for(let i=0;i<{count};i++){{ values.push(i); }}
                 const it = values.values();"
            ),
        );
        // The control uses the same structural method dispatch and result
        // reads, but reuses both results and advances its cursor in Wasm.
        let dispatch = loop_cost(
            "iterator-dispatch",
            &format!(
                "const done: IteratorResult<number> = {{ done: true, value: undefined }};
                 const item: IteratorResult<number> = {{ done: false, value: 1 }};
                 let remaining = {count};
                 const it: Iterator<number> = {{
                     next(): IteratorResult<number> {{ return remaining-- > 0 ? item : done; }}
                 }};"
            ),
        );
        let steps = (count + 1) * CALL;
        // Allow one flat charge for differences in the first field lookup.
        // Each subsequent step should pay only CALL, including its result.
        assert!(
            (dispatch + steps..=dispatch + steps + CALL).contains(&actual),
            "iterator {count}: fuel {actual}, dispatch {dispatch}, steps {steps}"
        );
    }

    let mut callback_default_costs = Vec::new();
    for count in [128, 256] {
        let padding = "x".repeat(count * 32);
        let declaration =
            format!("function work(n:number, padding:unknown=\"{padding}\"):void {{ }}");
        let setup =
            format!("const values:number[]=[]; for(let i=0;i<{count};i++){{ values.push(i); }}");
        let baseline = host_fuel(
            "callback-default-baseline",
            &format!("{declaration} function main(): number {{ {setup} return 0; }}"),
        );
        let actual = host_fuel(
            "callback-default",
            &format!(
                "{declaration} function main(): number {{ {setup} values.forEach(work); return 0; }}"
            ),
        ) - baseline;
        eprintln!("callback default {count}: {actual}");
        // A default is compiled into the callee itself, so dispatching `work`
        // as a callback never parses its long default from metadata.
        assert!(
            actual < PARSE.cost((count * 32) as u64),
            "a callback's default must not be parsed: {actual}"
        );
        callback_default_costs.push(actual);
        let old = if count == 128 { 593_152 } else { 2_365_952 };
        assert!(actual < old / 2);
    }
    assert!(callback_default_costs[1] < callback_default_costs[0] * 5 / 2);

    let mut options_costs = Vec::new();
    for count in [128, 256] {
        let fields = (0..count)
            .map(|i| format!("p{i}: {i},"))
            .collect::<String>();
        let setup = format!("const bag = {{ days: 1, {fields} }};");
        let baseline = host_fuel(
            "options-baseline",
            &format!("function main(): number {{ {setup} return 0; }}"),
        );
        let actual = host_fuel(
            "options",
            &format!(
                "function main(): number {{ {setup} for (let i=0;i<{count};i++) {{ Temporal.Duration.from(bag); }} return 0; }}"
            ),
        ) - baseline;
        eprintln!("options {count}: {actual}");
        options_costs.push(actual);
        let old = if count == 128 { 1_801_984 } else { 7_175_680 };
        assert!(actual < old / 2, "options: {actual} >= half of old {old}");
    }

    assert!(options_costs[1] < options_costs[0] * 5 / 2);

    for method in ["trim", "trimStart", "trimEnd", "toUpperCase", "toLowerCase"] {
        let mut costs = Vec::new();
        for count in [65536, 131072] {
            let setup = format!("const s = \"x\".repeat({count});");
            let baseline = host_fuel(
                "string-transform-baseline",
                &format!("function main(): number {{ {setup} return 0; }}"),
            );
            let actual = host_fuel(
                "string-transform",
                &format!("function main(): number {{ {setup} return s.{method}().length % 10; }}"),
            ) - baseline;
            eprintln!("{method} {count}: {actual}");
            let old = if count == 65536 { 147_472 } else { 294_928 };
            assert!(
                actual < old - SCAN.cost(count as u64) / 2,
                "{method}: {actual}, old {old}"
            );
            costs.push(actual);
        }
        assert!(costs[1] < costs[0] * 5 / 2, "{method}: {costs:?}");
    }

    for (method, statement, per_call, old_cost) in [
        (
            "fill",
            "bytes.fill(7,i,i+1);",
            CALL + COPY.cost(1),
            [6144_u64, 20480],
        ),
        (
            "copy",
            "bytes.copyWithin(i,0,1);",
            CALL + 2 * COPY.cost(1),
            [6144, 20480],
        ),
        (
            "set",
            "bytes.set(source,i);",
            CALL + 2 * COPY.cost(1),
            [6272, 20736],
        ),
    ] {
        for (index, count) in [128_u64, 256].into_iter().enumerate() {
            let input =
                format!("const bytes=Uint8Array.alloc({count}); const source=new Uint8Array([1]);");
            let baseline = host_fuel(
                "usage-byte-range-base",
                &format!("function main():number{{{input} return 0;}}"),
            );
            let actual = host_fuel(
                "usage-byte-range",
                &format!(
                    "function main():number{{{input} for(let i=0;i<{count};i++){{{statement}}} return 0;}}"
                ),
            ) - baseline;
            assert_eq!(actual, count * per_call, "{method}");
            assert!(actual < old_cost[index] / 2, "{method}: {actual}");
        }
    }
    for count in [128_u64, 256] {
        let input = format!("const s=\"x\".repeat({count});");
        let baseline = host_fuel(
            "usage-number-predicate-base",
            &format!("function main():number{{{input} return 0;}}"),
        );
        let actual = host_fuel(
            "usage-number-predicate",
            &format!(
                "function main():number{{{input} for(let i=0;i<{count};i++){{Number.isNaN(s);Number.isFinite(s);Number.isInteger(s);Number.isSafeInteger(s);}} return 0;}}"
            ),
        ) - baseline;
        assert_eq!(actual, 4 * count * CALL);
        assert!(actual < 4 * count * (CALL + COPY.cost(count)));
    }

    // Adding unrelated files must not increase work below a literal glob prefix.
    let mut glob_fuel = Vec::new();
    for (index, count) in [128, 256].into_iter().enumerate() {
        let setup = format!(
            "mkdir('/wanted/nested',{{ recursive: true }}); mkdir('/unrelated',{{ recursive: true }}); writeText('/wanted/nested/file.ts','x'); for(let i=0;i<{count};i++){{writeText('/unrelated/'+i.toString()+'.ts','x');}}"
        );
        let prefix =
            "import { mkdir, writeText } from 'submilli:fs'; import { glob } from 'submilli:code';";
        let baseline = host_fuel(
            "usage-glob-base",
            &format!("{prefix} function main():number{{{setup} return 0;}}"),
        );
        let actual = host_fuel(
            "usage-glob-prefix",
            &format!(
                "{prefix} function main():number{{{setup} assert(glob('wanted/nested/*.ts').entries.length===1); return 0;}}"
            ),
        ) - baseline;
        assert!(actual < [112_162, 214_562][index] / 2, "glob: {actual}");
        glob_fuel.push(actual);
    }
    assert_eq!(glob_fuel[0], glob_fuel[1]);

    let mut diff_fuel = Vec::new();
    for (index, lines) in [128, 256].into_iter().enumerate() {
        let setup = format!("const a=\"x\\n\".repeat({lines});const b=\"y\\n\"+a.slice(2);");
        let prefix = "import { diffText } from 'submilli:code';";
        let baseline = host_fuel(
            "usage-diff-base",
            &format!("{prefix} function main():number{{{setup} return 0;}}"),
        );
        let actual = host_fuel(
            "usage-diff-linear",
            &format!("{prefix} function main():number{{{setup} diffText(a,b); return 0;}}"),
        ) - baseline;
        assert!(actual < [98_902, 394_390][index] / 2, "diff: {actual}");
        diff_fuel.push(actual);
    }
    assert!(diff_fuel[1] <= diff_fuel[0] * 21 / 10, "{diff_fuel:?}");

    // Double both text and nesting: the old intermediate-string charge grew
    // nearly fourfold. Shared default serialization copies output linearly.
    for (method, old) in [
        ("JSON.stringify(value)", [17_925_u64, 68_729]),
        ("(value as unknown[]).toString()", [16_832, 66_400]),
    ] {
        let mut added = Vec::new();
        for (index, units) in [4096, 8192].into_iter().enumerate() {
            let input = format!(
                "let value: unknown = \"x\".repeat({units}); for (let i=0; i<{}; i++) {{ value=[value]; }}",
                units / 256
            );
            let baseline = host_fuel(
                "usage-shared-serializer-base",
                &format!("function main(): number {{ {input} return 0; }}"),
            );
            let actual = host_fuel(
                "usage-shared-serializer",
                &format!("function main(): number {{ {input} {method}; return 0; }}"),
            ) - baseline;
            assert!(
                actual < old[index] / 2,
                "{method}: {actual} versus old {}",
                old[index]
            );
            added.push(actual);
        }
        assert!(added[1] <= added[0] * 22 / 10, "{method}: {added:?}");
    }

    // Identical keys share a prefix group. Doubling key length adds precisely
    // one key copy per item and one pair scan per other item, rather than
    // copies for every merge comparison in the old implementation.
    let mut key_costs = Vec::new();
    for units in [1024_u64, 2048] {
        let input = format!(
            "const key = \"x\".repeat({units}); const values: string[] = []; for (let i=0; i<128; i++) {{ values.push(key); }}"
        );
        let baseline = host_fuel(
            "usage-sort-keys-base",
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        key_costs.push(
            host_fuel(
                "usage-sort-keys",
                &format!("function main(): number {{ {input} values.sort(); return 0; }}"),
            ) - baseline,
        );
    }
    assert_eq!(
        key_costs[1] - key_costs[0],
        128 * COPY.cost(1024) + 127 * SCAN.cost(2048)
    );

    for n in [128_u64, 256] {
        for (method, per_call) in [
            (
                "exec",
                CALL + REGEX.cost(1) + SCAN.cost(1) + COPY.cost(1) + ELEM.cost(1),
            ),
            ("test", CALL + REGEX.cost(1)),
        ] {
            let input = format!("const s = \"x\".repeat({n}); const r = /x/g;");
            let baseline = host_fuel(
                &format!("usage-regex-{method}-{n}-base"),
                &format!("function main(): number {{ {input} return 0; }}"),
            );
            let actual = host_fuel(
                &format!("usage-regex-{method}-{n}"),
                &format!(
                    "function main(): number {{ {input} for (let i = 0; i < {n}; i++) {{ r.{method}(s); }} return 0; }}"
                ),
            ) - baseline;
            let decoding = COPY.cost(n) + SCAN.cost(n);
            assert_eq!(actual, decoding + n * per_call);
            // Old exec cost 21,760/80,384: every call paid full decoding.
            assert!(actual < n * (decoding + per_call));
        }
        for (pattern, slots) in [("/x/g", 0_u64), ("/x|()()()()()()()()/g", 8)] {
            let input = format!("const s = \"x\".repeat({n}); const r = {pattern};");
            let creation_baseline = host_fuel(
                &format!("usage-matchall-create-{slots}-{n}-base"),
                &format!("function main(): number {{ {input} \"\".matchAll(r); return 0; }}"),
            );
            let creation = host_fuel(
                &format!("usage-matchall-create-{slots}-{n}"),
                &format!("function main(): number {{ {input} s.matchAll(r); return 0; }}"),
            ) - creation_baseline;
            // Creation decodes the input but does not search or build matches.
            assert_eq!(creation, COPY.cost(n) + SCAN.cost(n));

            // Equal next-call counts cancel iterator dispatch overhead. The
            // empty alternative's final match also occurs on the empty input,
            // so only the n one-character matches remain in the difference.
            let steps = n + if slots == 0 { 1 } else { 2 };
            let baseline = host_fuel(
                &format!("usage-matchall-{slots}-{n}-base"),
                &format!(
                    "function main(): number {{ {input} const matches = \"\".matchAll(r); for (let i=0; i<{steps}; i++) {{ matches.next(); }} return 0; }}"
                ),
            );
            let actual = host_fuel(
                &format!("usage-matchall-{slots}-{n}"),
                &format!(
                    "function main(): number {{ {input} const matches = s.matchAll(r); for (let i=0; i<{steps}; i++) {{ matches.next(); }} return 0; }}"
                ),
            ) - baseline;
            assert_eq!(
                actual,
                COPY.cost(n)
                    + SCAN.cost(n)
                    + n * (REGEX.cost(1) + SCAN.cost(1) + COPY.cost(1) + ELEM.cost(slots + 1))
            );
        }
    }

    for n in [128_u64, 256] {
        let input = format!(
            "const key = \"x\".repeat({n}); const m = new Map<string, number>(); m.set(key, 1);"
        );
        let baseline = host_fuel(
            &format!("usage-cached-key-{n}-base"),
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        let actual = host_fuel(
            &format!("usage-cached-key-{n}"),
            &format!(
                "function main(): number {{ {input} for (let i=0; i<{n}; i++) {{ m.get(key); }} return 0; }}"
            ),
        ) - baseline;
        // Old cost was 14,848/41,984: key hashing and equality copied units
        // on every lookup. Now just get/hash/equals calls and one probe.
        assert_eq!(actual, n * (3 * CALL + ELEM.cost(1)));

        let input = format!("const a = \"x\".repeat({n}); const b = \"x\".repeat({n}+1);");
        let baseline = host_fuel(
            &format!("usage-length-equals-{n}-base"),
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        let actual = host_fuel(
            &format!("usage-length-equals-{n}"),
            &format!(
                "function main(): number {{ {input} for (let i=0; i<{n}; i++) {{ Object.is(a,b); }} return 0; }}"
            ),
        ) - baseline;
        assert_eq!(actual, n * 2 * CALL);
    }

    // These measured pre-fix costs include constant-hash collision chains.
    // Subtract key construction so this checks insertion, including resizes.
    for (name, key_type, make_key, old_cost) in [
        ("number", "number", "i", [238_286_u64, 903_144]),
        (
            "instant",
            "Temporal.Instant",
            "Temporal.Instant.fromEpochMilliseconds(i)",
            [238_286, 903_144],
        ),
        (
            "map",
            "Map<number, number>",
            "new Map<number, number>()",
            [238_286, 903_144],
        ),
        (
            "set",
            "Set<number>",
            "new Set<number>()",
            [238_286, 903_144],
        ),
        (
            "error",
            "Error",
            "new Error(i.toString())",
            [254_914, 969_180],
        ),
        (
            "regex",
            "RegExp",
            "new RegExp(\"x\", \"\")",
            [238_286, 903_144],
        ),
        ("closure", "() => number", "() => i", [100_158, 364_616]),
    ] {
        let mut measured = [0_u64; 2];
        for (index, n) in [128, 256].into_iter().enumerate() {
            let input = format!(
                "const keys: ({key_type})[] = []; for (let i=0; i<{n}; i++) {{ keys.push({make_key}); }} const m = new Map<{key_type}, number>();"
            );
            let baseline = host_fuel(
                &format!("usage-hash-{name}-{n}-base"),
                &format!("function main(): number {{ {input} return 0; }}"),
            );
            measured[index] = host_fuel(
                &format!("usage-hash-{name}-{n}"),
                &format!(
                    "function main(): number {{ {input} for (let i=0; i<keys.length; i++) {{ m.set(keys[i], i); }} return 0; }}"
                ),
            ) - baseline;
            assert!(
                measured[index] * 2 < old_cost[index],
                "{name}/{n}: {}",
                measured[index]
            );
        }
        // Capacity doubles; a small allowance covers hash-dependent probes.
        // The measured old ratios were 3.6–3.8, so they fail this bound.
        assert!(measured[1] * 10 <= measured[0] * 22, "{name}: {measured:?}");
    }

    // Dynamic field insertion and lookup formerly scanned the entire receiver.
    // These baselines include key construction; subtract it and, for reads,
    // subtract insertion as well to isolate each operation's work.
    for (operation, old_cost) in [
        ("insert", [254_144_u64, 1_016_192]),
        ("read", [174_272_u64, 692_608]),
        ("hasOwn", [12_736_u64, 41_856]),
    ] {
        let mut measured = [0_u64; 2];
        for (index, n) in [128, 256].into_iter().enumerate() {
            let input = format!(
                "const keys: string[] = []; for (let i=0; i<{n}; i++) {{ keys.push(i.toString()); }} const r: Record<string, number> = {{}};"
            );
            let insert = "for (let i=0; i<keys.length; i++) { r[keys[i]]=i; }";
            let (setup, work) = if operation == "insert" {
                (input, insert.to_string())
            } else {
                (
                    format!("{input} {insert}"),
                    if operation == "hasOwn" {
                        "for (let i=0; i<keys.length; i++) { Object.hasOwn(r, keys[i]); }"
                    } else {
                        "for (let i=0; i<keys.length; i++) { r[keys[i]]; }"
                    }
                    .to_string(),
                )
            };
            let baseline = host_fuel(
                &format!("usage-object-{operation}-{n}-base"),
                &format!("function main(): number {{ {setup} return 0; }}"),
            );
            measured[index] = host_fuel(
                &format!("usage-object-{operation}-{n}"),
                &format!("function main(): number {{ {setup} {work} return 0; }}"),
            ) - baseline;
            let improvement_factor = if operation == "hasOwn" { 1 } else { 2 };
            assert!(
                measured[index] * improvement_factor < old_cost[index],
                "{operation}/{n}: {}",
                measured[index]
            );
        }
        assert!(
            measured[1] * 10 <= measured[0] * 22,
            "{operation}: {measured:?}"
        );
    }

    for (name, operation, calls_per_entry) in [
        ("remove", "remove(\"/tree\", { recursive: true });", 4),
        ("move", "move(\"/tree\", \"/renamed\");", 2),
    ] {
        let mut empty_cost = 0;
        for n in [0_u64, 128, 256] {
            let input = format!(
                "mkdir(\"/tree\", {{ recursive: true }}); for (let i = 0; i < {n}; i++) {{ writeText(\"/tree/file\" + String(i), \"x\"); }}"
            );
            let import = "import { mkdir, writeText, remove, move } from \"submilli:fs\";";
            let baseline = host_fuel(
                &format!("usage-fs-{name}-{n}-baseline"),
                &format!("{import} function main(): number {{ {input} return 0; }}"),
            );
            let actual = host_fuel(
                &format!("usage-fs-{name}-{n}"),
                &format!("{import} function main(): number {{ {input} {operation} return 0; }}"),
            ) - baseline;
            if n == 0 {
                empty_cost = actual;
                continue;
            }
            // Both old host bodies charged only their flat gated syscall, so
            // their entry-dependent delta was zero despite the native walks.
            assert_eq!(
                actual - empty_cost,
                SYSCALL.cost(calls_per_entry * n),
                "{name}"
            );
        }
    }

    // A structural visit budget does not change the cost of accepted walks:
    // two array snapshots, one hook per element, and the outer hook. `===`
    // calls the hook directly, with no host call around it.
    for n in [128_u64, 256] {
        let input = format!(
            "const a: number[] = []; const b: number[] = [];
             for (let i = 0; i < {n}; i++) {{ a.push(i); b.push(i); }}"
        );
        let baseline = host_fuel(
            &format!("usage-structural-{n}-baseline"),
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        let actual = host_fuel(
            &format!("usage-structural-{n}"),
            &format!(
                "function main(): number {{ {input} const x: unknown = a; const y: unknown = b; const same = x === y; return 0; }}"
            ),
        ) - baseline;
        assert_eq!(actual, CALL + ELEM.cost(2 * n) + n * CALL);
    }

    let mut empty_json_cost = 0;
    for n in [0_u64, 128, 256] {
        let input =
            format!("const a: number[] = []; for (let i = 0; i < {n}; i++) {{ a.push(7); }}");
        let baseline = host_fuel(
            &format!("usage-typed-json-{n}-baseline"),
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        let actual = host_fuel(
            &format!("usage-typed-json-{n}"),
            &format!(
                "function main(): number {{ {input} JSON.stringify({{items:a}}); return 0; }}"
            ),
        ) - baseline;
        if n == 0 {
            empty_json_cost = actual;
            continue;
        }
        // Both passes still charge each value. Streaming adds individually
        // rounded leaf/append/growth charges rather than a whole-output SCAN.
        // These measured deltas pin those terms as well as the visit charge.
        let string_work = match n {
            128 => 470,
            256 => 942,
            _ => unreachable!(),
        };
        assert_eq!(actual - empty_json_cost, ELEM.cost(2 * n) + string_work);
    }

    for (name, operation, expected_delta) in [
        (
            "file-copy",
            "copy(\"/input\", \"/output\", false);",
            IO.cost(128),
        ),
        (
            "line-read",
            "for (const line of lines(\"/input\")) { const n = line.length; }",
            IO.cost(128) + SCAN.cost(2 * 128) + COPY.cost(128),
        ),
    ] {
        let mut costs = Vec::new();
        for n in [128, 256] {
            let input = format!("writeText(\"/input\", \"x\".repeat({n}));");
            let source = |operation: &str| {
                format!(
                    "import {{writeText, copy, lines}} from \"submilli:fs\";
                 function main(): number {{ {input} {operation} return 0; }}"
                )
            };
            let baseline = host_fuel(&format!("usage-{name}-{n}-baseline"), &source(""));
            costs.push(host_fuel(&format!("usage-{name}-{n}"), &source(operation)) - baseline);
        }
        assert_eq!(costs[1] - costs[0], expected_delta, "{name}");
    }

    let mut copy_costs = Vec::new();
    for n in [2, 4] {
        let source = |operation: &str| {
            format!(
                "import {{mkdir, writeText, copy}} from \"submilli:fs\";
             function main(): number {{ mkdir(\"/input\", {{ recursive: false }});
             for (let i = 0; i < {n}; i++) {{ writeText(\"/input/\" + i.toString(), \"\"); }}
             {operation} return 0; }}"
            )
        };
        let baseline = host_fuel(&format!("usage-copy-entries-{n}-baseline"), &source(""));
        copy_costs.push(
            host_fuel(
                &format!("usage-copy-entries-{n}"),
                &source("copy(\"/input\", \"/output\", true);"),
            ) - baseline,
        );
    }
    assert_eq!(copy_costs[1] - copy_costs[0], SYSCALL.cost(2));

    // `console` is a host-class object implementing the `Console` interface, so
    // each `console.log(s)` reads `"log"` through `#getField` and calls the
    // host-class closure adapter before `Console#log`. Calling it twice checks
    // both the one-time 1-slot index build and steady-state cached lookup.
    let log_name_len = "log".len() as u64;
    let first_index_build = ELEM.cost(8 + 2 + 1) // 8 min buckets + 2 header slots + 1 field
        + COPY.cost(log_name_len)
        + SCAN.cost(log_name_len)
        + ELEM.cost(1); // hash and insert `"log"`
    let get_field_lookup = CALL
        + COPY.cost(log_name_len) // copy `"log"` key argument
        + SCAN.cost(log_name_len) // hash lookup key
        + ELEM.cost(1) // probe bucket
        + COPY.cost(log_name_len)
        + SCAN.cost(log_name_len); // read and compare stored slot name
    let closure_adapter = CALL;
    for n in [128_u64, 256] {
        let input = format!("const s = \"x\".repeat({n});");
        let baseline = host_fuel(
            &format!("usage-console-{n}-baseline"),
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        let actual = host_fuel(
            &format!("usage-console-{n}"),
            &format!(
                "function main(): number {{ {input} console.log(s); console.log(s); return 0; }}"
            ),
        ) - baseline;
        // Snapshot the one-element rest array, then convert and write the string.
        let log_body = 2 * CALL + ELEM.cost(1) + COPY.cost(n) + SCAN.cost(n) + IO.cost(n + 1);
        assert_eq!(
            actual,
            first_index_build + 2 * (get_field_lookup + closure_adapter + log_body)
        );
    }

    for (digits, limbs) in [(128_u64, 7_u64), (256, 14)] {
        let input = format!("const s = \"7\".repeat({digits});");
        let baseline = host_fuel(
            &format!("usage-bigint-parse-{digits}-baseline"),
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        let actual = host_fuel(
            &format!("usage-bigint-parse-{digits}"),
            &format!("function main(): number {{ {input} BigInt(s); return 0; }}"),
        ) - baseline;
        // Previously 230/444 fuel: only marshalling, no decimal conversion.
        assert_eq!(
            actual,
            CALL + COPY.cost(digits)
                + SCAN.cost(digits)
                + COPY.cost(8 * limbs)
                + ELEM.cost(digits * digits.div_ceil(19))
        );
    }

    for limbs in [8_u64, 16] {
        let input = format!("const n = 2n ** {}n - 1n;", limbs * 64);
        let baseline = host_fuel(
            &format!("usage-bigint-hex-{limbs}-baseline"),
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        let actual = host_fuel(
            &format!("usage-bigint-hex-{limbs}"),
            &format!("function main(): number {{ {input} n.toString(16); return 0; }}"),
        ) - baseline;
        // Formatting these power-of-two radices extracts bits linearly.
        assert_eq!(
            actual,
            CALL + COPY.cost(8 * limbs)
                + ELEM.cost(limbs)
                + SCAN.cost(16 * limbs)
                + COPY.cost(16 * limbs)
        );
    }

    for n in [1_u64, 2] {
        let input =
            "const a = Temporal.ZonedDateTime.from(\"2024-03-09T12:00:00-05:00[US/Eastern]\");
                     const b = a.withTimeZone(\"America/New_York\");";
        let baseline = host_fuel(
            &format!("usage-zone-{n}-baseline"),
            &format!("function main(): number {{ {input} return 0; }}"),
        );
        let actual = host_fuel(
            &format!("usage-zone-{n}"),
            &format!(
                "function main(): number {{ {input}
                      for (let i = 0; i < {n}; i++) {{ a.equals(b); }} return 0; }}"
            ),
        ) - baseline;
        // Old transition walks added 162,056 fuel per comparison. Identity
        // lookup now costs exactly two bounded lookups plus argument reads.
        assert_eq!(
            actual,
            n * (CALL + 2 * TZ + SCAN.cost(10) + COPY.cost(10) + SCAN.cost(16) + COPY.cost(16))
        );
    }
}

#[test]
fn report_captures_fuel_exhaustion_in_top_level_code() {
    let out = run_script(
        "usage-top-level",
        "while (true) {} function main(): void {}",
        &["--report", "--fuel", "100000"],
    );
    assert!(!out.status.success());
    assert!(stdout(&out).is_empty());
    assert!(stderr(&out).contains("fuel exhausted"), "{}", stderr(&out));
    assert!(stderr(&out).contains("fuel: 100,000"), "{}", stderr(&out));
}

fn nightly_only_requested() -> bool {
    std::env::var("SUBMILLI_TEST_NIGHTLY_ONLY").is_ok_and(|value| {
        matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

#[test]
fn package_variables_use_cli_bindings_and_lint_warns_for_missing_declarations() {
    let tmp = tempfile::tempdir().unwrap();
    write_pied_piper_util_package_with_source(
        tmp.path(),
        r#"
        import { get } from "submilli:variables";
        /** Read browser configuration. */
        export function store(): string | undefined { return get("BROWSER_STORE_NAME"); }
    "#,
    );
    let policy = r#"name: variable-test
packages: ["@pied-piper/util"]
permissions:
  '@pied-piper/util':
    - capability: variables.get
      filter: name == "BROWSER_STORE_NAME"
      action: allow
"#;
    let blueprint = tmp.path().join("blueprint.yaml");
    write_blueprint(&blueprint, policy);
    let lint = run_with_submilli_home(
        &["blueprint".as_ref(), "lint".as_ref(), blueprint.as_os_str()],
        tmp.path(),
    );
    assert!(lint.status.success(), "{}", stderr(&lint));
    assert!(
        stderr(&lint).contains(
            "requires variable `BROWSER_STORE_NAME`, but `variables:` does not declare it"
        )
    );
    write_blueprint(
        &blueprint,
        &format!(
            "{policy}\nvariables:\n  USER_ID: {{ required: true }}\n  BROWSER_STORE_NAME: {{ alias: USER_ID, required: true }}\n"
        ),
    );
    let lint = run_with_submilli_home(
        &["blueprint".as_ref(), "lint".as_ref(), blueprint.as_os_str()],
        tmp.path(),
    );
    assert!(lint.status.success(), "{}", stderr(&lint));
    assert!(!stderr(&lint).contains("requires variable"));
    let script = tmp.path().join("variables.ts");
    fs::write(
        &script,
        r#"import { store } from "@pied-piper/util";
        function main(): string | undefined { return store(); }"#,
    )
    .unwrap();
    let output = run_with_submilli_home(
        &[
            "run".as_ref(),
            "--blueprint".as_ref(),
            blueprint.as_os_str(),
            "--var".as_ref(),
            "USER_ID=alice".as_ref(),
            script.as_os_str(),
        ],
        tmp.path(),
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output).trim(), "alice");
}

#[test]
fn main_returning_number_literal_unions_and_wrapper_methods_matches_node() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cases = [
        ("two.ts", "function main(): 1 | 2 { return 2; }", "2\n"),
        ("zero.ts", "function main(): 0 | 1 | 2 { return 0; }", "0\n"),
        (
            "float.ts",
            "function main(): 1.5 | 2.5 { return 2.5; }",
            "2.5\n",
        ),
        (
            "alias.ts",
            "type Code = 1 | 2;\nfunction main(): Code { return 1; }",
            "1\n",
        ),
        (
            "escaped.ts",
            "export const ref = main;\nfunction main(): 1 | 2 { return 2; }",
            "2\n",
        ),
        (
            "generic_return.ts",
            r#"
            function g<T>(_x: T): 1 | 2 { return 2; }
            function s<T>(x: T): -1 | 1 { return x ? 1 : -1; }
            function main(): string {
                const n: number = g(0);
                return `${String(g(0))}:${n}:${s(false)}`;
            }
            "#,
            "2:2:-1\n",
        ),
        (
            "wrapper.ts",
            r#"
            function callNum<T extends Number>(x: T): string { return x.toFixed(1); }
            function callStr<T extends String>(x: T): string { return `${x.length}:${x.toUpperCase()}`; }
            function callBool<T extends Boolean>(x: T): string { return `${x.valueOf()}:${x.toString()}`; }
            function main(): string {
                const n: Number = 3.25;
                const s: String = "ab";
                const b: Boolean = false;
                return `${n.toFixed(2)}|${callNum(n)}|${s.toUpperCase()}|${callStr(s)}|${b.toString()}|${callBool(b)}`;
            }
            "#,
            "3.25|3.3|AB|2:AB|false|false:false\n",
        ),
    ];

    for (filename, source, expected) in cases {
        let script = tmp.path().join(filename);
        fs::write(&script, source).expect("write script");
        let out = run(&["run".as_ref(), script.as_os_str()]);
        assert!(out.status.success(), "{filename} failed: {}", stderr(&out));
        assert_eq!(stdout(&out), expected, "unexpected output for {filename}");
    }
}
