use super::*;
use crate::runtime::{
    CheckOutcome, RuntimeConfig, Vfs, dispatch_main_async, install_runtime_async,
};
use serde_json::json;
use wasmtime::Linker;

#[tokio::test]
async fn repositories_use_selected_volume_subdirectories() {
    use crate::runtime::vfs::{Access, MountSpec};
    for named_root in [true, false] {
        let volume = tempfile::tempdir().unwrap();
        let vfs = if named_root {
            Vfs::external(volume.path().to_path_buf())
                .unwrap()
                .with_volume_name("shared")
                .with_subpath(Some("users/ada"))
                .unwrap()
        } else {
            Vfs::tempdir()
                .unwrap()
                .with_mount_subpath(
                    MountSpec {
                        guest_path: "/workspace".into(),
                        host: volume.path().to_path_buf(),
                        volume: "shared".into(),
                        access: Access::ReadWrite,
                        quota: None,
                    },
                    Some("users/ada"),
                )
                .unwrap()
                .with_cwd("/workspace")
                .unwrap()
        };
        run_source(
            r#"
            import { Repository } from "submilli:git";
            import * as fs from "submilli:fs";
            function main(): void {
                const repo = Repository.init("repo");
                fs.writeText("repo/note.txt", "hello");
                repo.add(["note.txt"]);
                repo.commit("initial");
                assert(Repository.open("repo").status().clean);
            }
            "#,
            test_data(vfs),
        )
        .await;
        assert!(volume.path().join("users/ada/repo/.git").is_dir());
        assert!(!volume.path().join("repo").exists());
    }
}

#[tokio::test]
async fn relative_repository_paths_use_vfs_cwd() {
    let vfs = Vfs::tempdir().unwrap().with_cwd("/work").unwrap();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const repo = Repository.init("repo");
            fs.writeText("repo/note.txt", "hello");
            repo.add(["note.txt"]);
            repo.commit("initial");
            assert(Repository.open("/work/repo").status().clean);
            assert(Repository.open("repo").log().commits[0].message === "initial");
            assert(!fs.exists("/repo"));
        }
        "#,
        test_data(vfs),
    )
    .await;
}

#[tokio::test]
async fn local_repository_round_trip() {
    let source = r#"
        import { Repository } from "submilli:git";
        import { writeText } from "submilli:fs";
        function main(): string {
            const repo = Repository.init("/repo");
            assert(repo.status().clean);
            writeText("/repo/hello.txt", "hello\n");
            assert(repo.status().entries.length === 1);
            repo.add(["hello.txt"]);
            const id = repo.commit("initial");
            assert(repo.status().clean);
            assert(repo.log().commits[0].message === "initial");
            assert(new TextDecoder().decode(repo.show("HEAD", "hello.txt")) === "hello\n");
            repo.createBranch("topic");
            repo.switchBranch("topic");
            assert(repo.status().branch === "topic");
            repo.addRemote("origin", "https://example.com/repo.git");
            assert(repo.remotes()[0].name === "origin");
            assert(Repository.open("/repo").branches().length === 2);
            return id;
        }
    "#;
    let vfs = Vfs::tempdir().unwrap();
    run_source(source, test_data(vfs.clone())).await;
    let native = std::process::Command::new("git")
        .args(["-C"])
        .arg(vfs.root().join("repo"))
        .args(["fsck", "--full"])
        .output()
        .unwrap();
    assert!(
        native.status.success(),
        "{}",
        String::from_utf8_lossy(&native.stderr)
    );
}

#[tokio::test]
async fn empty_commits_need_allow_empty() {
    let source = r#"
        import { Repository } from "submilli:git";
        import { writeText } from "submilli:fs";
        function refusal(commit: () => string): string {
            try { commit(); } catch (e: Error) { return e.message; }
            return "";
        }
        function main(): void {
            const repo = Repository.init("/repo");
            assert(refusal(() => repo.commit("root")).includes("no staged changes"));
            assert(refusal(() => repo.commit("root", {})).includes("no staged changes"));
            assert(refusal(() => repo.commit("root", { allowEmpty: undefined })).includes("no staged changes"));
            assert(repo.log().commits.length === 0);
            const root = repo.commit("root", { allowEmpty: true });
            assert(repo.ls("HEAD").length === 0);
            writeText("/repo/notes.md", "notes\n");
            repo.add(["notes.md"]);
            const notes = repo.commit("notes", { allowEmpty: false });
            assert(refusal(() => repo.commit("unchanged", { allowEmpty: false })).includes("no staged changes"));
            assert(refusal(() => repo.commit("  ", { allowEmpty: true })).includes("message must not be empty"));
            writeText("/repo/notes.md", "unstaged\n");
            const decision = repo.commit("decision: keep notes", { allowEmpty: true });
            assert(!repo.status().clean);
            assert(new TextDecoder().decode(repo.show("HEAD", "notes.md")) === "notes\n");
            const log = repo.log().commits;
            assert(log.length === 3);
            assert(log[0].id === decision && log[0].message === "decision: keep notes");
            assert(log[1].id === notes && log[2].id === root);
            assert(repo.diff({ mode: "refs", from: notes, to: decision }).patch === "");
        }
    "#;
    let vfs = Vfs::tempdir().unwrap();
    run_source(source, test_data(vfs.clone())).await;
    let root = vfs.root().join("repo");
    let tree = |revision: &str| native(&root, &["rev-parse", &format!("{revision}^{{tree}}")]);
    assert_eq!(tree("HEAD"), tree("HEAD~1"));
    assert_eq!(
        tree("HEAD~2"),
        native(&root, &["hash-object", "-t", "tree", "/dev/null"])
    );
    assert_eq!(
        native(&root, &["rev-list", "--max-parents=0", "HEAD"]),
        native(&root, &["rev-parse", "HEAD~2"])
    );
    native(&root, &["fsck", "--full"]);
}

#[test]
fn allow_empty_reads_only_a_boolean() {
    use serde_json::json;
    assert!(!super::allow_empty(&Value::Null).unwrap());
    assert!(!super::allow_empty(&json!({})).unwrap());
    assert!(!super::allow_empty(&json!({ "allowEmpty": null })).unwrap());
    assert!(!super::allow_empty(&json!({ "allowEmpty": false })).unwrap());
    assert!(super::allow_empty(&json!({ "allowEmpty": true })).unwrap());
    let error = super::allow_empty(&json!({ "allowEmpty": "yes" })).unwrap_err();
    assert_eq!(
        error.to_string(),
        "git.commit: options.allowEmpty must be a boolean"
    );
}

#[tokio::test]
async fn allow_empty_commits_still_need_the_commit_grant() {
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.security_check = Arc::new(GitGrants {
        allowed: &["git.init", "git.open", "git.read", "git.write"],
    });
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.init("/repo");
            let denied = "";
            try { repo.commit("root", { allowEmpty: true }); }
            catch (e: PermissionDeniedError) { denied = e.capability + "|" + e.reason; }
            assert(denied === "git.commit|not granted");
            assert(repo.log().commits.length === 0);
        }
    "#,
        data,
    )
    .await;
}

#[tokio::test]
async fn list_and_file_history_use_the_commit_not_the_worktree() {
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import { mkdir, remove, writeText } from "submilli:fs";
        function paths(entries: { path: string; kind: string }[]): string {
            return entries.map((entry) => entry.kind + ":" + entry.path).join(",");
        }
        function main(): void {
            const repo = Repository.init("/repo");
            mkdir("/repo/notes");
            writeText("/repo/notes/a.md", "one\n");
            writeText("/repo/notes/b.md", "keep\n");
            writeText("/repo/other.txt", "other\n");
            repo.add(["."]);
            const first = repo.commit("first");
            writeText("/repo/notes/a.md", "two\n");
            repo.add(["notes/a.md"]);
            const second = repo.commit("second");
            writeText("/repo/other.txt", "changed\n");
            repo.add(["other.txt"]);
            repo.commit("third");
            remove("/repo/notes/a.md");
            repo.add(["notes/a.md"]);
            repo.commit("delete a");
            writeText("/repo/notes/staged.md", "staged\n");
            repo.add(["notes/staged.md"]);
            writeText("/repo/notes/dirty.md", "dirty\n");

            assert(paths(repo.ls(first, "notes")) === "file:notes/a.md,file:notes/b.md");
            assert(paths(repo.ls(first)) === "directory:notes,file:other.txt");
            assert(new TextDecoder().decode(repo.show(first, "notes/a.md")) === "one\n");
            assert(paths(repo.ls("HEAD", "notes")) === "file:notes/b.md", "deleted, staged, and dirty files stay out");
            const atHead = repo.log({ path: "notes/a.md", limit: 1 }).commits[0].message;
            assert(atHead === "delete a");
            assert(repo.log({ path: "notes/a.md", ref: second, limit: 1 }).commits[0].id === second);
            assert(repo.log({ path: "notes/a.md", ref: first, limit: 1 }).commits[0].id === first);
            const filtered = repo.log({ path: "notes/a.md" }).commits.map((commit) => commit.message).join(",");
            assert(filtered === "delete a,second,first");
            assert(repo.log().commits[0].message === "delete a");
            assert(repo.log({ limit: 1, offset: 1 }).commits[0].message === "third");
        }
        "#,
        test_data(Vfs::tempdir().unwrap()),
    )
    .await;
}

#[tokio::test]
async fn path_filtered_log_skips_a_merge_that_did_not_change_the_file() {
    let vfs = Vfs::tempdir().unwrap();
    let repo = vfs.root().join("repo");
    std::fs::create_dir(&repo).unwrap();
    native(&repo, &["init", "-b", "main"]);
    native(&repo, &["config", "user.name", "Agent"]);
    native(&repo, &["config", "user.email", "agent@example.com"]);
    std::fs::create_dir(repo.join("notes")).unwrap();
    std::fs::write(repo.join("notes/a.md"), "one\n").unwrap();
    std::fs::write(repo.join("notes/b.md"), "keep\n").unwrap();
    native(&repo, &["add", "."]);
    native(&repo, &["commit", "-m", "first"]);
    std::fs::write(repo.join("notes/a.md"), "two\n").unwrap();
    native(&repo, &["commit", "-am", "second"]);
    native(&repo, &["checkout", "-b", "side", "HEAD~1"]);
    std::fs::write(repo.join("notes/b.md"), "side\n").unwrap();
    native(&repo, &["commit", "-am", "side"]);
    native(&repo, &["checkout", "main"]);
    native(&repo, &["merge", "--no-ff", "side", "-m", "merge"]);
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function messages(path: string): string {
            return Repository.open("/repo").log({ path, limit: 10 }).commits.map((commit) => commit.message).join(",");
        }
        function main(): void {
            assert(messages("notes/a.md") === "second\n,first\n");
            assert(messages("notes/b.md") === "side\n,first\n");
            assert(Repository.open("/repo").log({ path: "notes/a.md", limit: 1 }).commits[0].message === "second\n");
        }
        "#,
        test_data(vfs),
    )
    .await;
}

#[tokio::test]
async fn file_history_keeps_a_shallow_boundary_and_an_explicit_ref_without_head() {
    let vfs = Vfs::tempdir().unwrap();
    let repo = vfs.root().join("repo");
    std::fs::create_dir(&repo).unwrap();
    native(&repo, &["init", "-b", "main"]);
    native(&repo, &["config", "user.name", "Agent"]);
    native(&repo, &["config", "user.email", "agent@example.com"]);
    std::fs::write(repo.join("README"), "notes\n").unwrap();
    native(&repo, &["add", "."]);
    native(&repo, &["commit", "-m", "notes"]);
    let id = String::from_utf8(native(&repo, &["rev-parse", "HEAD"])).unwrap();
    std::fs::write(repo.join(".git/shallow"), &id).unwrap();
    native(&repo, &["checkout", "--orphan", "temp"]);
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.open("/repo");
            assert(repo.log().commits.length === 0, "the orphan branch has no commits");
            const kept = repo.log({ path: "README", ref: "main", limit: 1 });
            assert(kept.commits.length === 1);
            assert(kept.commits[0].message === "notes\n");
            assert(repo.ls("main").length === 1);
        }
        "#,
        test_data(vfs),
    )
    .await;
}

#[tokio::test]
async fn undefined_method_completion_and_optional_options() {
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import { writeText } from "submilli:fs";
        function main(): void {
            const repo = Repository.init("/repo", undefined);
            writeText("/repo/hello.txt", "hello\n");
            assert(Object.is(repo.add(["hello.txt"]), undefined));
            repo.commit("initial");
            assert(Object.is(repo.createBranch("topic", undefined), undefined));
            assert(Object.is(repo.switchBranch("topic"), undefined));
            assert(repo.status().branch === "topic");
            assert(Object.is(repo.addRemote("origin", "https://example.com/old.git"), undefined));
            const changeUrl = () => repo.setRemoteUrl("origin", "https://example.com/new.git");
            assert(Object.is(changeUrl(), undefined));
            assert(repo.remotes()[0].url === "https://example.com/new.git");
            assert(repo.log(undefined).commits[0].message === "initial");
        }
        "#,
        test_data(Vfs::tempdir().unwrap()),
    )
    .await;
}

#[tokio::test]
async fn repository_class_construction_and_dispatch() {
    run_source(
        r#"
        import { Repository } from "submilli:git";
        class Checkout extends Repository {
            constructor(path: string) { super(path); }
            clean(): boolean { return this.status().clean; }
        }
        function optionalClean(repo: Repository | null | undefined): boolean | undefined {
            return repo?.status?.().clean;
        }
        function main(): void {
            const created: Repository = Repository.init("/repo");
            assert(created instanceof Repository);
            const opened = new Repository("/repo");
            assert(opened instanceof Repository);
            assert(opened.status?.().clean === true);
            assert(optionalClean(opened) === true);
            assert(optionalClean(null) === undefined);
            assert(optionalClean(undefined) === undefined);
            const status = () => opened.status();
            assert(status().clean);
            const checkout = new Checkout("/repo");
            assert(checkout instanceof Repository);
            assert(checkout instanceof Checkout);
            assert(checkout.clean());
            assert(checkout.status?.().clean === true);
            const nativeBase: Repository = checkout;
            assert(nativeBase.status?.().clean === true);
            assert(optionalClean(nativeBase) === true);
            let rejected = false;
            try { new Repository("/missing"); } catch (error) { rejected = true; }
            assert(rejected);
            assert(JSON.stringify(created) === "{}", "host repository omits private path");
            assert(JSON.stringify(created) === JSON.stringify(checkout), "guest subclass preserves privacy");
            const restored: unknown = JSON.parse(JSON.stringify(created));
            assert(!(restored instanceof Repository));
            const forged: unknown = { path: "/repo" };
            assert(!(forged instanceof Repository));
        }
        "#,
        test_data(Vfs::tempdir().unwrap()),
    )
    .await;
}

fn test_data(vfs: Vfs) -> StoreData {
    let mut data = StoreData::with_vfs("test-run".into(), vfs);
    data.git = Some(GitConfig {
        name: "Agent".into(),
        email: "agent@example.com".into(),
        username: Some("agent".into()),
    });
    data
}

/// Runs `source` with `fuel` to spend, returning how it ended and the host
/// fuel it was charged.
async fn run_program(source: &str, mut data: StoreData, fuel: u64) -> (wasmtime::Result<()>, u64) {
    let compiled = crate::compile_script(source, "git.ts", crate::FileId(0), &[], &[])
        .unwrap_or_else(|error| panic!("{error:#?}"));
    let cfg = RuntimeConfig {
        fuel,
        ..RuntimeConfig::default()
    };
    let engine = cfg.engine().unwrap();
    data.install_type_info(compiled.type_info.clone());
    let mut store = cfg.store(&engine, data).unwrap();
    let module = wasmtime::Module::new(&engine, &compiled.wasm).unwrap();
    let mut linker = Linker::new(&engine);
    install_runtime_async(&mut linker, &mut store)
        .await
        .unwrap();
    let instance = linker.instantiate_async(&mut store, &module).await.unwrap();
    let outcome = dispatch_main_async(&mut store, &instance).await.map(drop);
    if store.data().git_history.is_some() {
        assert_eq!(
            store.data().tenant_limits.host_attached_bytes(),
            4 * 1024 * 1024
        );
        store.data_mut().git_history = None;
    }
    assert_eq!(store.data().tenant_limits.host_attached_bytes(), 0);
    (outcome, store.data().host_fuel)
}

/// Runs `source` to completion, returning the host fuel it was charged.
async fn host_fuel_of(source: &str, data: StoreData) -> u64 {
    let (outcome, host_fuel) = run_program(source, data, RuntimeConfig::default().fuel).await;
    outcome.unwrap();
    host_fuel
}

async fn run_source_fuel(source: &str, data: StoreData, fuel: Option<u64>) -> Result<()> {
    run_program(source, data, fuel.unwrap_or(RuntimeConfig::default().fuel))
        .await
        .0
}

async fn run_source(source: &str, data: StoreData) {
    run_program(source, data, RuntimeConfig::default().fuel)
        .await
        .0
        .unwrap();
}

#[tokio::test]
async fn ignored_files_and_metadata_protection() {
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const repo = Repository.init("/repo");
            fs.writeText("/repo/.gitignore", "*.tmp\n");
            fs.writeText("/repo/ignored.tmp", "private");
            fs.writeText("/repo/kept", "kept");
            assert(repo.status().entries.length === 2);
            repo.add(["."]);
            repo.commit("initial");
            assert(repo.status().clean);
            let refused = false;
            try { fs.writeText("/repo/.git/HEAD", "corrupt"); } catch (e: Error) { refused = true; }
            assert(refused);
            refused = false;
            try { fs.remove("/repo", { recursive: true }); } catch (e: Error) { refused = true; }
            assert(refused);
            repo.createBranch("topic");
            refused = false;
            try { repo.switchBranch("topic"); } catch (e: Error) { refused = true; }
            assert(refused, "ignored local files are preserved by clean-only checkout");
            assert(fs.readText("/repo/ignored.tmp") === "private");
        }
    "#,
        test_data(Vfs::tempdir().unwrap()),
    )
    .await;
}

fn native(repo: &std::path::Path, args: &[&str]) -> Vec<u8> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[tokio::test]
async fn remote_url_replacement_preserves_native_configuration() {
    let vfs = Vfs::tempdir().unwrap();
    let repo = vfs.root().join("repo");
    std::fs::create_dir(&repo).unwrap();
    native(&repo, &["init", "-b", "main"]);
    let config = repo.join(".git/config");
    let mut original = std::fs::read_to_string(&config).unwrap();
    original.push_str("\n# Operator settings\n[remote \"origin\"]\nurl = https://example.com/old.git\nfetch = +refs/heads/main:refs/remotes/origin/main\npushurl = https://example.com/push.git\n[remote \"origin\"]\nurl = https://example.com/another.git\n[custom]\nvalue = preserved\n");
    std::fs::write(&config, original).unwrap();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.open("/repo");
            repo.setRemoteUrl("origin", "https://example.com/new.git");
            assert(repo.remotes()[0].url === "https://example.com/new.git");
        }
    "#,
        test_data(vfs.clone()),
    )
    .await;
    assert_eq!(
        native(&repo, &["remote", "get-url", "origin"]),
        b"https://example.com/new.git\n"
    );
    assert_eq!(
        native(&repo, &["config", "--get-all", "remote.origin.url"]),
        b"https://example.com/new.git\n"
    );
    assert_eq!(
        native(&repo, &["config", "--get-all", "remote.origin.fetch"]),
        b"+refs/heads/main:refs/remotes/origin/main\n"
    );
    assert_eq!(
        native(&repo, &["config", "--get", "remote.origin.pushurl"]),
        b"https://example.com/push.git\n"
    );
    assert_eq!(
        native(&repo, &["config", "--get", "custom.value"]),
        b"preserved\n"
    );
    assert!(
        std::fs::read_to_string(config)
            .unwrap()
            .contains("# Operator settings")
    );
}

#[cfg(unix)]
#[test]
fn patches_apply_file_lifecycle_and_mode_changes_with_native_git() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path();
    native(repo, &["init", "-b", "main"]);
    native(repo, &["config", "user.name", "Agent"]);
    native(repo, &["config", "user.email", "agent@example.com"]);
    for (name, text) in [
        ("deleted", "old\n"),
        ("deleted-empty", ""),
        ("executable", "script\n"),
        ("type-change", "target"),
        ("modified", "before\r\n"),
    ] {
        std::fs::write(repo.join(name), text).unwrap();
    }
    native(repo, &["add", "."]);
    native(repo, &["commit", "-m", "before"]);
    std::fs::remove_file(repo.join("deleted")).unwrap();
    std::fs::remove_file(repo.join("deleted-empty")).unwrap();
    std::fs::write(repo.join("added"), "new without newline").unwrap();
    std::fs::write(repo.join("added-empty"), "").unwrap();
    std::fs::write(repo.join("added-é"), "quoted path\n").unwrap();
    std::fs::write(repo.join("modified"), "after\r\n").unwrap();
    std::fs::set_permissions(
        repo.join("executable"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::fs::remove_file(repo.join("type-change")).unwrap();
    symlink("target", repo.join("type-change")).unwrap();
    native(repo, &["add", "."]);
    let expected_tree = native(repo, &["write-tree"]);
    let snapshot = storage::Snapshot::open_unmetered(
        &location::Location::at(repo),
        Arc::new(AtomicBool::new(false)),
        storage::MAX_WORKING_BYTES,
        false,
    )
    .unwrap();
    let diff = operations::read(&snapshot, "diff", &[json!({"mode":"staged"})]).unwrap();
    let patch = directory.path().join(".git/review.patch");
    std::fs::write(&patch, diff["patch"].as_str().unwrap()).unwrap();
    native(repo, &["reset", "--hard", "HEAD"]);
    native(
        repo,
        &["apply", "--check", "--index", patch.to_str().unwrap()],
    );
    native(repo, &["apply", "--index", patch.to_str().unwrap()]);
    assert_eq!(native(repo, &["write-tree"]), expected_tree);
}

#[test]
fn checkout_rejects_case_folded_file_directory_aliases() {
    for paths in [["A", "a/HEAD"], ["A/x", "a/y"], ["A/X", "a/x"]] {
        let files = storage::Files::from([
            (paths[0].into(), (0o120000, b".git".to_vec())),
            (paths[1].into(), (0o100644, b"replacement".to_vec())),
        ]);
        assert!(operations::validate_file_set(&files).is_err(), "{paths:?}");
    }
}

struct GitServer {
    repo: std::path::PathBuf,
    authentication: bool,
    oversized_response: bool,
}

#[async_trait::async_trait]
impl HttpClient for GitServer {
    async fn send(
        &self,
        _: &crate::stdlib::http::transport::HttpRequest,
    ) -> std::result::Result<
        crate::stdlib::http::transport::HttpResponse,
        crate::stdlib::http::transport::HttpError,
    > {
        panic!("Git must not use a redirect-following transport")
    }
    async fn send_without_redirects_to(
        &self,
        request: &crate::stdlib::http::transport::HttpRequest,
        body_out: &mut (dyn std::io::Write + Send),
    ) -> std::result::Result<
        crate::stdlib::http::transport::HttpResponse,
        crate::stdlib::http::transport::HttpError,
    > {
        use std::io::Write;
        if self.authentication {
            let auth = request
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("Authorization"));
            if let Some((_, value)) = auth {
                assert_eq!(value, "Basic YWdlbnQ6aG9zdC1vbmx5LXRva2Vu");
            } else {
                return Ok(crate::stdlib::http::transport::HttpResponse {
                    status: 401,
                    status_text: "Unauthorized".into(),
                    headers: vec![("www-authenticate".into(), "Basic realm=git".into())],
                    body: vec![],
                    final_url: request.url.clone(),
                });
            }
        }
        let (body, content_type) = if request.method == "GET" {
            let mut body = b"001e# service=git-upload-pack\n0000".to_vec();
            body.extend(native(
                &self.repo,
                &["upload-pack", "--stateless-rpc", "--advertise-refs", "."],
            ));
            if self.oversized_response {
                body.resize(4 * 1024 * 1024, b'x');
            }
            (body, "application/x-git-upload-pack-advertisement")
        } else {
            let mut child = std::process::Command::new("git")
                .arg("-C")
                .arg(&self.repo)
                .args(["upload-pack", "--stateless-rpc", "."])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&request.body)
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success());
            (output.stdout, "application/x-git-upload-pack-result")
        };
        body_out.write_all(&body).unwrap();
        Ok(crate::stdlib::http::transport::HttpResponse {
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), content_type.into())],
            body: Vec::new(),
            final_url: request.url.clone(),
        })
    }
    async fn download(
        &self,
        _: &crate::stdlib::http::transport::HttpRequest,
        _: &mut (dyn std::io::Write + Send),
    ) -> std::result::Result<
        crate::stdlib::http::transport::DownloadMeta,
        crate::stdlib::http::transport::HttpError,
    > {
        unreachable!()
    }
}

#[tokio::test]
async fn smart_http_clone_and_fast_forward_pull() {
    let upstream = tempfile::tempdir().unwrap();
    native(upstream.path(), &["init", "-b", "trunk"]);
    native(upstream.path(), &["config", "user.name", "Upstream"]);
    native(
        upstream.path(),
        &["config", "user.email", "upstream@example.com"],
    );
    std::fs::write(upstream.path().join("hello"), "one").unwrap();
    native(upstream.path(), &["add", "."]);
    native(upstream.path(), &["commit", "-m", "one"]);
    let http = Arc::new(GitServer {
        repo: upstream.path().to_owned(),
        authentication: false,
        oversized_response: false,
    });
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();
    data.security_check = Arc::new(GitGrants {
        allowed: &["git.clone", "git.read"],
    });
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.clone("https://example.com/repo.git", "/repo");
            assert(repo.status().clean);
            assert(repo.status().branch === "trunk");
            assert(repo.log().commits[0].message === "one\n");
        }
    "#,
        data,
    )
    .await;
    std::fs::write(upstream.path().join("hello"), "two").unwrap();
    native(upstream.path(), &["commit", "-am", "two"]);
    let mut data = test_data(vfs.clone());
    data.http_client = http;
    data.security_check = Arc::new(GitGrants {
        allowed: &["git.fetch", "git.open", "git.read"],
    });
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.open("/repo");
            repo.fetch(undefined, undefined);
            const update = repo.pull(undefined, undefined);
            assert(update.previous !== update.current);
            assert(repo.status().clean);
            assert(repo.status().branch === "trunk");
            assert(new TextDecoder().decode(repo.show("HEAD", "hello")) === "two");
        }
    "#,
        data,
    )
    .await;
    native(&vfs.root().join("repo"), &["fsck", "--full"]);
}

struct Token(std::sync::atomic::AtomicU64);
impl SecretProvider for Token {
    fn get<'a>(
        &'a self,
        name: &'a str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<Option<String>, String>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            assert_eq!(name, "GIT_TOKEN");
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(Some("host-only-token".into()))
        })
    }
}

struct GitGrants {
    allowed: &'static [&'static str],
}
impl SecurityCheck for GitGrants {
    fn check(&self, caller: &str, capability: &str, context: &Value) -> CheckOutcome {
        assert_eq!(caller, "main");
        if self.allowed.contains(&capability) && context["path"] == "/repo" {
            CheckOutcome::Allow { rule: None }
        } else {
            CheckOutcome::Deny {
                rule: None,
                reason: "not granted".into(),
            }
        }
    }
}

#[tokio::test]
async fn clone_grant_includes_authentication_without_other_grants() {
    let upstream = tempfile::tempdir().unwrap();
    native(upstream.path(), &["init", "-b", "main"]);
    native(upstream.path(), &["config", "user.name", "Upstream"]);
    native(
        upstream.path(),
        &["config", "user.email", "upstream@example.com"],
    );
    std::fs::write(upstream.path().join("hello"), "one").unwrap();
    native(upstream.path(), &["add", "."]);
    native(upstream.path(), &["commit", "-m", "one"]);
    let http = Arc::new(GitServer {
        repo: upstream.path().to_owned(),
        authentication: true,
        oversized_response: false,
    });
    let secret = Arc::new(Token(std::sync::atomic::AtomicU64::new(0)));
    let mut data = test_data(Vfs::tempdir().unwrap());
    data.http_client = http.clone();
    data.secret_provider = secret.clone();
    data.security_check = Arc::new(GitGrants {
        allowed: &["git.fetch"],
    });
    let denied_vfs = data.vfs.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            let denied = false;
            try { Repository.clone("https://example.com/repo.git", "/repo"); }
            catch (e: PermissionDeniedError) { denied = true; }
            assert(denied);
        }
    "#,
        data,
    )
    .await;
    assert_eq!(secret.0.load(Ordering::Relaxed), 0);
    assert!(!denied_vfs.root().join("repo/.git").exists());
    let mut data = test_data(Vfs::tempdir().unwrap());
    data.http_client = http;
    data.secret_provider = secret.clone();
    data.security_check = Arc::new(GitGrants {
        allowed: &["git.clone"],
    });
    let cloned = data.vfs.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.clone("https://example.com/repo.git", "/repo");
            let readDenied = "";
            try { repo.status(); }
            catch (e: PermissionDeniedError) {
                readDenied = e.caller + "|" + e.capability + "|" + e.reason;
            }
            if (readDenied !== "main|git.read|not granted") throw new Error("read after clone: " + readDenied);
            let fetchDenied = false;
            try { repo.fetch(); }
            catch (e: PermissionDeniedError) { fetchDenied = true; }
            assert(fetchDenied);
            let initDenied = false;
            try { Repository.init("/repo"); }
            catch (e: PermissionDeniedError) { initDenied = true; }
            assert(initDenied);
        }
    "#,
        data,
    )
    .await;
    assert_eq!(
        std::fs::read_to_string(cloned.root().join("repo/hello")).unwrap(),
        "one"
    );
    assert!(secret.0.load(Ordering::Relaxed) > 0);
}

#[tokio::test]
async fn init_and_commit_remain_separate_from_repository_access() {
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.security_check = Arc::new(GitGrants {
        allowed: &["git.init"],
    });
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            Repository.init("/repo");
            let denied = false;
            try { Repository.init("/elsewhere"); }
            catch (e: PermissionDeniedError) { denied = true; }
            assert(denied);
        }
    "#,
        data,
    )
    .await;
    assert!(!vfs.root().join("elsewhere").exists());
    let root = vfs.root().join("repo");
    native(&root, &["config", "user.name", "Native"]);
    native(&root, &["config", "user.email", "native@example.com"]);
    std::fs::write(root.join("hello"), "one").unwrap();
    native(&root, &["add", "."]);
    native(&root, &["commit", "-m", "one"]);
    let mut data = test_data(vfs.clone());
    data.security_check = Arc::new(GitGrants {
        allowed: &["git.open", "git.read", "git.write"],
    });
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.open("/repo");
            assert(repo.status().clean);
            assert(repo.log().commits.length === 1);
            repo.diff();
            repo.show("HEAD", "hello");
            repo.ls("HEAD", "");
            repo.createBranch("topic");
            repo.switchBranch("topic");
            assert(repo.branches().length === 2);
            repo.addRemote("origin", "https://example.com/repo.git");
            repo.setRemoteUrl("origin", "https://example.com/other.git");
            assert(repo.remotes().length === 1);
            repo.add(["hello"]);
            let denied = false;
            try { repo.commit("denied"); }
            catch (e: PermissionDeniedError) { denied = true; }
            assert(denied);
        }
    "#,
        data,
    )
    .await;
    std::fs::write(root.join("hello"), "two").unwrap();
    native(&root, &["add", "hello"]);
    let mut data = test_data(vfs.clone());
    data.security_check = Arc::new(GitGrants {
        allowed: &["git.open", "git.commit"],
    });
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.open("/repo");
            let writeDenied = "";
            try { repo.add(["hello"]); }
            catch (e: PermissionDeniedError) {
                writeDenied = e.caller + "|" + e.capability + "|" + e.reason;
            }
            if (writeDenied !== "main|git.write|not granted") throw new Error("stage before commit: " + writeDenied);
            repo.commit("two");
        }
    "#,
        data,
    )
    .await;
    let committed = String::from_utf8(native(&root, &["log", "-1", "--format=%s"])).unwrap();
    assert_eq!(committed.trim(), "two");
}

const MEMORY_PACKAGE: &str = "@submilli/memory";

struct MemoryPolicy;

impl SecurityCheck for MemoryPolicy {
    fn check(&self, caller: &str, capability: &str, context: &Value) -> CheckOutcome {
        let path = context.get("path").and_then(Value::as_str).unwrap_or("");
        let allowed = caller == MEMORY_PACKAGE
            && path == "/memory"
            && matches!(
                capability,
                "git.open" | "git.read" | "git.write" | "git.init" | "git.commit"
            );
        if allowed {
            CheckOutcome::Allow { rule: None }
        } else {
            CheckOutcome::Deny {
                rule: None,
                reason: "not granted".into(),
            }
        }
    }
}

#[tokio::test]
async fn repository_access_follows_the_current_caller_and_path() {
    let vfs = Vfs::tempdir().unwrap();
    let memory = vfs.root().join("memory");
    std::fs::create_dir(&memory).unwrap();
    native(&memory, &["init", "-q", "-b", "main"]);
    native(&memory, &["config", "user.name", "Native"]);
    native(&memory, &["config", "user.email", "native@example.com"]);
    std::fs::write(memory.join("hello"), "one").unwrap();
    native(&memory, &["add", "."]);
    native(&memory, &["commit", "-m", "one"]);

    let package = crate::compile_package(
        MEMORY_PACKAGE,
        crate::ModulePath::from("lib"),
        &[crate::PackageSourceModule {
            path: crate::ModulePath::from("lib"),
            source: r#"
                import { Repository } from "submilli:git";
                export function open(path: string): Repository {
                    return Repository.open(path);
                }
                export function deniedOpen(path: string): string {
                    try { Repository.open(path); return "allowed"; }
                    catch (error: PermissionDeniedError) {
                        return error.caller + "|" + error.capability + "|" + error.reason + "|" + error.message;
                    }
                }
                export function inspect(repo: Repository): string {
                    const status = repo.status();
                    const history = repo.log({ limit: 1 });
                    const diff = repo.diff();
                    const shown = new TextDecoder().decode(repo.show("HEAD", "hello"));
                    const listed = repo.ls("HEAD", "");
                    return status.clean + ":" + history.commits.length + ":" + diff.patch.length
                        + ":" + shown + ":" + listed.length + ":" + repo.branches().length
                        + ":" + repo.remotes().length;
                }
                export function change(repo: Repository): void {
                    repo.add(["hello"]);
                    repo.createBranch("topic");
                    repo.switchBranch("topic");
                    repo.addRemote("origin", "https://example.com/repo.git");
                    repo.setRemoteUrl("origin", "https://example.com/other.git");
                }
                export function branchCount(repo: Repository): number {
                    return repo.branches().length;
                }
            "#,
        }],
        &[],
    )
    .unwrap_or_else(|error| panic!("{error:#?}"));

    let mut data = test_data(vfs.clone());
    data.security_check = Arc::new(MemoryPolicy);
    run_with_package(
        r#"
        import { Repository } from "submilli:git";
        import { open, deniedOpen, inspect, change, branchCount } from "@submilli/memory";
        function denial(path: string): string {
            try { Repository.open(path); return "allowed"; }
            catch (error: PermissionDeniedError) {
                return error.caller + "|" + error.capability + "|" + error.reason + "|" + error.message;
            }
        }
        function main(): void {
            const missing = denial("/missing");
            const existing = denial("/memory");
            let constructed = "";
            try { new Repository("/memory"); constructed = "allowed"; }
            catch (error: PermissionDeniedError) {
                constructed = error.caller + "|" + error.capability + "|" + error.reason + "|" + error.message;
            }
            let constructedMissing = "";
            try { new Repository("/absent"); constructedMissing = "allowed"; }
            catch (error: PermissionDeniedError) {
                constructedMissing = error.caller + "|" + error.capability + "|" + error.reason + "|" + error.message;
            }
            if (missing !== existing) throw new Error("open errors differ: [" + missing + "] [" + existing + "]");
            if (constructed !== existing) throw new Error("constructor error differs: [" + constructed + "]");
            if (constructedMissing !== missing) throw new Error("absent constructor differs: [" + constructedMissing + "]");
            if (missing.indexOf("main|git.open|not granted|") !== 0) throw new Error("main denial: " + missing);
            if (missing.indexOf("not found") >= 0 || missing.indexOf("does not exist") >= 0) {
                throw new Error("denial reveals existence: " + missing);
            }

            const packageMissing = deniedOpen("/missing");
            if (packageMissing.indexOf("@submilli/memory|git.open|not granted|") !== 0) throw new Error("package denial: " + packageMissing);
            if (packageMissing !== deniedOpen("/other")) throw new Error("package path errors differ: " + deniedOpen("/other"));

            const repo = open("/memory");
            assert(open("memory") instanceof Repository);
            function denied(capability: string, call: () => void): void {
                try { call(); throw new Error("allowed " + capability); }
                catch (error: PermissionDeniedError) {
                    const actual = error.caller + "|" + error.capability + "|" + error.reason;
                    if (actual !== "main|" + capability + "|not granted") throw new Error(capability + ": " + actual);
                }
            }
            denied("git.read", () => { repo.status(); });
            denied("git.read", () => { repo.log(); });
            denied("git.read", () => { repo.diff(); });
            denied("git.read", () => { repo.show("HEAD", "hello"); });
            denied("git.read", () => { repo.ls("HEAD", ""); });
            denied("git.read", () => { repo.branches(); });
            denied("git.read", () => { repo.remotes(); });
            denied("git.write", () => { repo.add(["hello"]); });
            denied("git.write", () => { repo.createBranch("smuggled"); });
            denied("git.write", () => { repo.switchBranch("topic"); });
            denied("git.write", () => { repo.addRemote("origin", "https://example.com/repo.git"); });
            denied("git.write", () => { repo.setRemoteUrl("origin", "https://example.com/other.git"); });

            const report = inspect(repo);
            if (report !== "true:1:0:one:1:1:0") throw new Error("inspect: " + report);
            change(repo);
            if (branchCount(repo) !== 2) throw new Error("branches: " + branchCount(repo));
        }
        "#,
        &package,
        data,
    )
    .await;
    assert!(!vfs.root().join("missing").exists());
    assert!(!vfs.root().join("absent").exists());
    assert!(!vfs.root().join("other").exists());
    native(&memory, &["rev-parse", "--verify", "topic"]);
}

async fn run_with_package(source: &str, package: &crate::CompiledPackage, mut data: StoreData) {
    let compiled = crate::compile_script(
        source,
        "git.ts",
        crate::FileId(0),
        &[&package.declaration],
        &[],
    )
    .unwrap_or_else(|error| panic!("{error:#?}"));
    let cfg = RuntimeConfig::default();
    let engine = cfg.engine().unwrap();
    data.install_type_info(compiled.type_info.clone());
    let mut store = cfg.store(&engine, data).unwrap();
    let script = wasmtime::Module::new(&engine, &compiled.wasm).unwrap();
    let package_module = wasmtime::Module::new(&engine, &package.wasm).unwrap();
    let mut linker = Linker::new(&engine);
    install_runtime_async(&mut linker, &mut store)
        .await
        .unwrap();
    let linked = [crate::runtime::LinkedPackageModule {
        module: &package_module,
        declaration: &package.declaration,
        type_info: &package.type_info,
    }];
    crate::runtime::install_package_modules_async(&mut linker, &mut store, &linked)
        .await
        .unwrap();
    let instance = linker.instantiate_async(&mut store, &script).await.unwrap();
    dispatch_main_async(&mut store, &instance).await.unwrap();
}

#[test]
fn unsafe_urls_and_metadata_paths_are_rejected() {
    for url in [
        "http://example.com/repo",
        "ssh://example.com/repo",
        "file:///tmp/repo",
        "https://agent:token@example.com/repo",
        "https://example.com/repo?token=secret",
        "https://example.com/repo#fragment",
    ] {
        assert!(transport::validate_url(url).is_err(), "{url}");
    }
    for path in [
        ".git/HEAD",
        ".GiT/config",
        "../outside",
        "/absolute",
        "a/../../outside",
        "git~1/HEAD",
        "a/.git/config",
    ] {
        assert!(storage::validate_path(path).is_err(), "{path}");
    }
}

#[cfg(unix)]
#[test]
fn metadata_writes_through_aliases_and_hardlinks_are_refused() {
    use crate::runtime::fs::{resolve_content, resolve_link};
    let vfs = Vfs::tempdir().unwrap();
    let root = vfs.dir().unwrap();
    for alias in ["git~1", ".git ", ".g\u{200c}it"] {
        assert!(
            resolve_content(&vfs, "/", alias)
                .unwrap()
                .create_dir()
                .is_err(),
            "{alias}"
        );
    }
    root.create_dir_all("repo/.git").unwrap();
    root.write("repo/.git/HEAD", "protected").unwrap();
    root.symlink("repo/.git", "alias").unwrap();
    root.hard_link("repo/.git/HEAD", root, "hardlink").unwrap();
    assert!(
        resolve_content(&vfs, "/", "/alias/HEAD")
            .unwrap()
            .create()
            .is_err()
    );
    assert!(
        resolve_content(&vfs, "/", "/alias/new")
            .unwrap()
            .create()
            .is_err()
    );
    assert!(
        resolve_content(&vfs, "/", "/hardlink")
            .unwrap()
            .append()
            .is_err()
    );
    assert!(
        resolve_link(&vfs, "/", "/repo")
            .unwrap()
            .remove_dir_all()
            .is_err()
    );
    assert_eq!(root.read("repo/.git/HEAD").unwrap(), b"protected");
}

#[tokio::test]
async fn cancellation_keeps_resources_until_worker_cleanup() {
    let vfs = Vfs::tempdir().unwrap();
    let root = vfs.root().to_owned();
    let data = test_data(vfs.clone());
    let budget = WorkingBudget::reserve(&data.tenant_limits, "status").unwrap();
    let cancelled = Arc::new(AtomicBool::new(false));
    let guard = CancelOnDrop::new(cancelled.clone(), Arc::new(tokio::sync::Notify::new()));
    let (started, ready) = tokio::sync::oneshot::channel();
    let (finish, cleanup) = std::sync::mpsc::channel();
    let mut workers = crate::runtime::blocking::BlockingWork::default();
    let mut worker = Box::pin(workers.spawn(move || {
        let _budget = budget;
        let _vfs = vfs;
        started.send(()).unwrap();
        cleanup
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        Ok::<_, wasmtime::Error>(())
    }));
    tokio::select! {
        _ = &mut worker => panic!("worker finished before cleanup"),
        result = ready => result.unwrap(),
    }

    drop(worker);
    drop(guard);
    assert!(cancelled.load(Ordering::Relaxed));
    let cleanup = workers.finish();
    tokio::pin!(cleanup);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut cleanup)
            .await
            .is_err()
    );
    assert!(root.exists());
    assert!(data.tenant_limits.host_attached_bytes() > 0);
    finish.send(()).unwrap();
    cleanup.await.unwrap();
    assert_eq!(data.tenant_limits.host_attached_bytes(), 0);
    drop(data);
    assert!(!root.exists());
}

#[test]
fn repository_docs_expose_class_factories_and_capabilities() {
    let docs = crate::packages::docs(MODULE_NAME).unwrap();
    for declaration in [
        "class Repository",
        "constructor(path: string)",
        "static open(",
        "static init(",
        "static clone(",
        "@capability git.open",
        "@capability git.read",
        "@capability git.write",
        "@capability git.init",
        "@capability git.clone",
        "@capability git.fetch",
        "@capability git.push",
        "@capability git.commit",
        "push(",
    ] {
        assert!(
            docs.declarations.contains(declaration),
            "missing {declaration}: {}",
            docs.declarations
        );
    }
    assert!(!docs.declarations.contains("function init("));
}

/// A Git operation that needs more fuel than the run has stops before it
/// publishes, and the run ends in the runtime's own out-of-fuel trap, charged
/// no more than it had.
#[tokio::test]
async fn git_runs_out_of_fuel_like_any_other_work() {
    let source = r#"
        import { Repository } from "submilli:git";
        function main(): void {
            Repository.open("/repo").add(["."]);
        }
    "#;
    let repository = || {
        let vfs = Vfs::tempdir().unwrap();
        let repo = vfs.root().join("repo");
        std::fs::create_dir(&repo).unwrap();
        native(&repo, &["init", "-q", "-b", "main"]);
        for number in 0..2_000 {
            let path = repo.join(format!("d{:02}/f{number:05}", number % 50));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("file {number}\n")).unwrap();
        }
        vfs
    };
    let needed = host_fuel_of(source, test_data(repository())).await;
    // With a quarter of what it needs, `add` stops before it publishes.
    let vfs = repository();
    let (outcome, host_fuel) = run_program(source, test_data(vfs.clone()), needed / 4).await;
    let error = outcome.unwrap_err();
    assert_eq!(
        error.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::OutOfFuel),
        "{error:?}"
    );
    assert!(host_fuel <= needed / 4, "{host_fuel}");
    assert!(
        !vfs.root().join("repo/.git/index").exists(),
        "nothing was staged into the repository"
    );
}

/// A fetch pays for what it inflates, not for what it transfers: two packs
/// of about the same size on the wire cost what their contents do.
#[tokio::test]
async fn fetch_fuel_follows_what_the_pack_inflates_to() {
    let mut fuel = Vec::new();
    // Repetitive, and random bytes of about the same compressed size.
    let repetitive = vec![b'a'; 5_000_000];
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let random: Vec<u8> = (0..8_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect();
    for contents in [repetitive, random] {
        let upstream = tempfile::tempdir().unwrap();
        native(upstream.path(), &["init", "-q", "-b", "main"]);
        native(upstream.path(), &["config", "user.name", "Upstream"]);
        native(
            upstream.path(),
            &["config", "user.email", "upstream@example.com"],
        );
        std::fs::write(upstream.path().join("data"), &contents).unwrap();
        native(upstream.path(), &["add", "."]);
        native(upstream.path(), &["commit", "-q", "-m", "data"]);
        let vfs = Vfs::tempdir().unwrap();
        let mut data = test_data(vfs.clone());
        data.http_client = Arc::new(GitServer {
            repo: upstream.path().to_owned(),
            authentication: false,
            oversized_response: false,
        });
        fuel.push(
            host_fuel_of(
                r#"
                import { Repository } from "submilli:git";
                function main(): void {
                    const repo = Repository.init("/repo");
                    repo.addRemote("origin", "https://example.com/repo.git");
                    repo.fetch("origin", "main");
                }
            "#,
                data,
            )
            .await,
        );
    }
    assert!(
        fuel[0] > 10 * fuel[1],
        "5 MB inflated cost {}, 8 KB cost {}",
        fuel[0],
        fuel[1]
    );
}

#[tokio::test]
async fn worker_panic_bypasses_guest_catch_and_allows_same_store_follow_up() {
    let source = r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): number {
            try { Repository.init("/panic-init-repo"); }
            catch (error) { fs.writeText("/caught", "must not run"); }
            return 42;
        }
    "#;
    let compiled = crate::compile_script(source, "git.ts", crate::FileId(0), &[], &[]).unwrap();
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    executor::inject_worker_panic_for_path("/panic-init-repo");
    data.install_type_info(compiled.type_info.clone());
    let config = RuntimeConfig::default();
    let engine = config.engine().unwrap();
    let mut store = config.store_async(&engine, data).unwrap();
    crate::runtime::install_tenant_limits(&mut store);
    let module = wasmtime::Module::new(&engine, &compiled.wasm).unwrap();
    let mut linker = Linker::new(&engine);
    install_runtime_async(&mut linker, &mut store)
        .await
        .unwrap();
    let instance = linker.instantiate_async(&mut store, &module).await.unwrap();
    let error = dispatch_main_async(&mut store, &instance)
        .await
        .unwrap_err();
    assert!(
        error.is::<crate::runtime::host::FatalHostError>(),
        "{error:#}"
    );
    assert!(
        error.is::<crate::runtime::blocking::BlockingWorkError>(),
        "{error:#}"
    );
    assert!(error.to_string().contains("blocking worker panicked"));
    assert!(!vfs.root().join("caught").exists());
    store.data_mut().blocking_work.finish().await.unwrap();
    assert_eq!(store.data().tenant_limits.host_attached_bytes(), 0);
    assert_eq!(
        dispatch_main_async(&mut store, &instance).await.unwrap(),
        Some("42".into())
    );
    assert!(!vfs.root().join("caught").exists());
}

#[tokio::test]
async fn failed_remote_conversion_can_exhaust_fuel_after_worker_settlement() {
    let vfs = Vfs::tempdir().unwrap();
    let repo = vfs.root().join("repo");
    std::fs::create_dir(&repo).unwrap();
    native(&repo, &["init", "-b", "main"]);
    native(
        &repo,
        &["remote", "add", "origin", "https://example.com/repo.git"],
    );
    let http = Arc::new(GitServer {
        repo,
        authentication: false,
        oversized_response: true,
    });
    let source = r#"
        import { Repository } from "submilli:git";
        function main(): void { Repository.open("/repo").fetch(); }
    "#;
    let mut errors = Vec::new();
    for fuel in [None, Some(50_000)] {
        let mut data = test_data(vfs.clone());
        data.http_client = http.clone();
        errors.push(run_source_fuel(source, data, fuel).await.unwrap_err());
    }
    assert!(
        errors[0].to_string().contains("Transport handshake failed"),
        "{}",
        errors[0]
    );
    // Exception construction is outside the effect and uses normal fuel checks.
    assert_eq!(
        errors[1].downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::OutOfFuel)
    );
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void { assert(Repository.open("/repo").status().clean); }
    "#,
        test_data(vfs),
    )
    .await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PushAuthMode {
    None,
    Always,
    PostOnly,
}

struct PushServer {
    repo: std::path::PathBuf,
    auth: PushAuthMode,
    get_count: std::sync::atomic::AtomicUsize,
    post_count: std::sync::atomic::AtomicUsize,
    post_401_count: std::sync::atomic::AtomicUsize,
}

impl PushServer {
    fn new(repo: std::path::PathBuf, auth: PushAuthMode) -> Self {
        Self {
            repo,
            auth,
            get_count: std::sync::atomic::AtomicUsize::new(0),
            post_count: std::sync::atomic::AtomicUsize::new(0),
            post_401_count: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

#[async_trait::async_trait]
impl HttpClient for PushServer {
    async fn send(
        &self,
        _: &crate::stdlib::http::transport::HttpRequest,
    ) -> std::result::Result<
        crate::stdlib::http::transport::HttpResponse,
        crate::stdlib::http::transport::HttpError,
    > {
        panic!("Git must not use a redirect-following transport")
    }

    async fn send_without_redirects_to(
        &self,
        request: &crate::stdlib::http::transport::HttpRequest,
        body_out: &mut (dyn std::io::Write + Send),
    ) -> std::result::Result<
        crate::stdlib::http::transport::HttpResponse,
        crate::stdlib::http::transport::HttpError,
    > {
        use std::io::Write;
        let is_post = request.method == "POST";
        let needs_auth = match self.auth {
            PushAuthMode::None => false,
            PushAuthMode::Always => true,
            PushAuthMode::PostOnly => is_post,
        };
        if needs_auth {
            let auth = request
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("Authorization"));
            if let Some((_, value)) = auth {
                assert_eq!(value, "Basic YWdlbnQ6aG9zdC1vbmx5LXRva2Vu");
            } else {
                if is_post {
                    self.post_401_count.fetch_add(1, Ordering::SeqCst);
                }
                return Ok(crate::stdlib::http::transport::HttpResponse {
                    status: 401,
                    status_text: "Unauthorized".into(),
                    headers: vec![("www-authenticate".into(), "Basic realm=git".into())],
                    body: vec![],
                    final_url: request.url.clone(),
                });
            }
        }
        let is_receive = request.url.contains("git-receive-pack");
        let (service, subcmd, advertise_prefix) = if is_receive {
            (
                "git-receive-pack",
                "receive-pack",
                b"001f# service=git-receive-pack\n0000".as_slice(),
            )
        } else {
            (
                "git-upload-pack",
                "upload-pack",
                b"001e# service=git-upload-pack\n0000".as_slice(),
            )
        };
        let (body, content_type) = if request.method == "GET" {
            self.get_count.fetch_add(1, Ordering::SeqCst);
            let mut body = advertise_prefix.to_vec();
            body.extend(native(
                &self.repo,
                &[subcmd, "--stateless-rpc", "--advertise-refs", "."],
            ));
            (body, format!("application/x-{service}-advertisement"))
        } else {
            self.post_count.fetch_add(1, Ordering::SeqCst);
            let mut child = std::process::Command::new("git")
                .arg("-C")
                .arg(&self.repo)
                .args([subcmd, "--stateless-rpc", "."])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&request.body)
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            (output.stdout, format!("application/x-{service}-result"))
        };
        body_out.write_all(&body).unwrap();
        Ok(crate::stdlib::http::transport::HttpResponse {
            status: 200,
            status_text: "OK".into(),
            headers: vec![("content-type".into(), content_type)],
            body: Vec::new(),
            final_url: request.url.clone(),
        })
    }

    async fn download(
        &self,
        _: &crate::stdlib::http::transport::HttpRequest,
        _: &mut (dyn std::io::Write + Send),
    ) -> std::result::Result<
        crate::stdlib::http::transport::DownloadMeta,
        crate::stdlib::http::transport::HttpError,
    > {
        unreachable!()
    }
}

fn bare_upstream() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    native(dir.path(), &["init", "--bare", "-b", "main"]);
    native(dir.path(), &["config", "http.receivepack", "true"]);
    dir
}

#[tokio::test]
async fn smart_http_push_create_fast_forward_up_to_date_and_explicit_branch() {
    let upstream = bare_upstream();
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const repo = Repository.init("/repo");
            repo.addRemote("origin", "https://example.com/repo.git");
            fs.writeText("/repo/a.txt", "one\n");
            repo.add(["a.txt"]);
            const c1 = repo.commit("first");

            // 1. Create main on empty bare remote.
            const r1 = repo.push();
            assert(r1.branch === "main");
            assert(r1.previous === undefined);
            assert(r1.current === c1);
            assert(r1.upToDate === false);

            // 2. Push again: upToDate, no POST.
            const r2 = repo.push();
            assert(r2.branch === "main");
            assert(r2.previous === c1);
            assert(r2.current === c1);
            assert(r2.upToDate === true);

            // 3. Fast-forward update.
            fs.writeText("/repo/b.txt", "two\n");
            repo.add(["b.txt"]);
            const c2 = repo.commit("second");
            const r3 = repo.push("origin", "main");
            assert(r3.branch === "main");
            assert(r3.previous === c1);
            assert(r3.current === c2);
            assert(r3.upToDate === false);

            // 4. Push an explicit non-current branch.
            repo.createBranch("feature");
            repo.switchBranch("feature");
            fs.writeText("/repo/feat.txt", "feat\n");
            repo.add(["feat.txt"]);
            const c3 = repo.commit("feature commit");
            repo.switchBranch("main");
            const r4 = repo.push("origin", "feature");
            assert(r4.branch === "feature");
            assert(r4.previous === undefined);
            assert(r4.current === c3);
            assert(r4.upToDate === false);
        }
    "#,
        data,
    )
    .await;

    // 4 GETs (one per push), 3 POSTs (upToDate skipped POST).
    assert_eq!(http.get_count.load(Ordering::SeqCst), 4);
    assert_eq!(http.post_count.load(Ordering::SeqCst), 3);

    native(upstream.path(), &["fsck", "--full", "--strict"]);
    let local_repo = vfs.root().join("repo");
    let main_id =
        String::from_utf8(native(&local_repo, &["rev-parse", "refs/heads/main"])).unwrap();
    let feat_id =
        String::from_utf8(native(&local_repo, &["rev-parse", "refs/heads/feature"])).unwrap();
    assert_eq!(
        String::from_utf8(native(upstream.path(), &["rev-parse", "refs/heads/main"])).unwrap(),
        main_id
    );
    assert_eq!(
        String::from_utf8(native(
            upstream.path(),
            &["rev-parse", "refs/heads/feature"]
        ))
        .unwrap(),
        feat_id
    );
    // Remote-tracking refs updated locally.
    assert_eq!(
        String::from_utf8(native(
            &local_repo,
            &["rev-parse", "refs/remotes/origin/main"]
        ))
        .unwrap(),
        main_id
    );
    assert_eq!(
        String::from_utf8(native(
            &local_repo,
            &["rev-parse", "refs/remotes/origin/feature"]
        ))
        .unwrap(),
        feat_id
    );
}

#[tokio::test]
async fn push_authorization_is_scoped_and_checked_before_network_or_secrets() {
    struct ScopedPushGrant;
    impl SecurityCheck for ScopedPushGrant {
        fn check(&self, caller: &str, capability: &str, context: &Value) -> CheckOutcome {
            assert_eq!(caller, "main");
            if matches!(
                capability,
                "git.init"
                    | "git.open"
                    | "git.read"
                    | "git.write"
                    | "git.commit"
                    | "git.fetch"
                    | "fs.write"
            ) {
                return CheckOutcome::Allow { rule: None };
            }
            if capability == "git.push"
                && context["path"] == "/repo"
                && context["remoteName"] == "origin"
                && context["remote"] == "https://example.com/repo.git"
                && context["branch"] == "allowed"
            {
                return CheckOutcome::Allow { rule: None };
            }
            CheckOutcome::Deny {
                rule: None,
                reason: "branch push denied".into(),
            }
        }
    }

    let upstream = bare_upstream();
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::Always,
    ));
    let secret = Arc::new(Token(std::sync::atomic::AtomicU64::new(0)));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();
    data.secret_provider = secret.clone();
    data.security_check = Arc::new(ScopedPushGrant);
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const repo = Repository.init("/repo");
            repo.addRemote("origin", "https://example.com/repo.git");
            fs.writeText("/repo/f.txt", "hello\n");
            repo.add(["f.txt"]);
            repo.commit("init");
            let denied = "";
            try { repo.push(); }
            catch (e: PermissionDeniedError) {
                denied = e.capability + "|" + e.reason;
            }
            assert(denied === "git.push|branch push denied");
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http.get_count.load(Ordering::SeqCst), 0);
    assert_eq!(http.post_count.load(Ordering::SeqCst), 0);
    assert_eq!(secret.0.load(Ordering::Relaxed), 0);

    // Allowed branch succeeds.
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();
    data.secret_provider = secret.clone();
    data.security_check = Arc::new(ScopedPushGrant);
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.open("/repo");
            repo.createBranch("allowed");
            const res = repo.push("origin", "allowed");
            assert(res.branch === "allowed");
            assert(res.upToDate === false);
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http.get_count.load(Ordering::SeqCst), 1);
    assert_eq!(http.post_count.load(Ordering::SeqCst), 1);
    // GET authenticated once on 401; POST sent auth on first attempt (no duplicate pack upload).
    assert_eq!(http.post_401_count.load(Ordering::SeqCst), 0);
    assert!(secret.0.load(Ordering::Relaxed) >= 1);
}

#[tokio::test]
async fn push_handles_post_only_authentication_challenge() {
    let upstream = bare_upstream();
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::PostOnly,
    ));
    let secret = Arc::new(Token(std::sync::atomic::AtomicU64::new(0)));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();
    data.secret_provider = secret.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const repo = Repository.init("/repo");
            repo.addRemote("origin", "https://example.com/repo.git");
            fs.writeText("/repo/f.txt", "post-auth\n");
            repo.add(["f.txt"]);
            repo.commit("init");
            const res = repo.push();
            assert(res.branch === "main");
            assert(res.upToDate === false);
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http.get_count.load(Ordering::SeqCst), 1);
    assert_eq!(http.post_401_count.load(Ordering::SeqCst), 1);
    assert_eq!(http.post_count.load(Ordering::SeqCst), 1);
    assert_eq!(secret.0.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn push_refuses_non_fast_forward_unborn_detached_symbolic_alias_and_hook_rejection() {
    let upstream = bare_upstream();
    // Seed upstream with an initial commit from a separate working tree.
    let other = tempfile::tempdir().unwrap();
    native(other.path(), &["init", "-b", "main"]);
    native(other.path(), &["config", "user.name", "Other"]);
    native(other.path(), &["config", "user.email", "other@example.com"]);
    std::fs::write(other.path().join("base.txt"), "base\n").unwrap();
    native(other.path(), &["add", "."]);
    native(other.path(), &["commit", "-m", "base"]);
    native(
        other.path(),
        &["remote", "add", "origin", upstream.path().to_str().unwrap()],
    );
    native(other.path(), &["push", "origin", "main"]);

    // 1. Diverged local history: refused locally before POST.
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const repo = Repository.init("/repo");
            repo.addRemote("origin", "https://example.com/repo.git");
            fs.writeText("/repo/local.txt", "diverged\n");
            repo.add(["local.txt"]);
            repo.commit("diverged");
            let msg = "";
            try { repo.push(); }
            catch (e) { msg = String(e); }
            assert(msg.includes("non-fast-forward"));
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http.get_count.load(Ordering::SeqCst), 1);
    assert_eq!(http.post_count.load(Ordering::SeqCst), 0);

    // 2. Unborn branch: refused before any HTTP request.
    let http_unborn = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let mut data = test_data(Vfs::tempdir().unwrap());
    data.http_client = http_unborn.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.init("/empty");
            repo.addRemote("origin", "https://example.com/repo.git");
            let failed = false;
            try { repo.push(); } catch (e) { failed = true; }
            assert(failed);
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http_unborn.get_count.load(Ordering::SeqCst), 0);
    assert_eq!(http_unborn.post_count.load(Ordering::SeqCst), 0);

    // 3. Detached HEAD: refused before any HTTP request.
    let vfs_detached = Vfs::tempdir().unwrap();
    let detached_dir = vfs_detached.root().join("repo");
    std::fs::create_dir(&detached_dir).unwrap();
    native(&detached_dir, &["init", "-b", "main"]);
    native(&detached_dir, &["config", "user.name", "Detached"]);
    native(
        &detached_dir,
        &["config", "user.email", "detached@example.com"],
    );
    native(
        &detached_dir,
        &["remote", "add", "origin", "https://example.com/repo.git"],
    );
    std::fs::write(detached_dir.join("a"), "a").unwrap();
    native(&detached_dir, &["add", "."]);
    native(&detached_dir, &["commit", "-m", "init"]);
    let head = String::from_utf8(native(&detached_dir, &["rev-parse", "HEAD"])).unwrap();
    native(&detached_dir, &["checkout", "--detach", head.trim()]);
    let http_detached = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let mut data = test_data(vfs_detached);
    data.http_client = http_detached.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            let msg = "";
            try { Repository.open("/repo").push(); }
            catch (e) { msg = String(e); }
            assert(msg.includes("detached HEAD"));
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http_detached.get_count.load(Ordering::SeqCst), 0);

    // 3b. Symbolic local branch alias: refused before any HTTP request.
    let vfs_sym = Vfs::tempdir().unwrap();
    let sym_dir = vfs_sym.root().join("repo");
    std::fs::create_dir(&sym_dir).unwrap();
    native(&sym_dir, &["init", "-b", "main"]);
    native(&sym_dir, &["config", "user.name", "Sym"]);
    native(&sym_dir, &["config", "user.email", "sym@example.com"]);
    native(
        &sym_dir,
        &["remote", "add", "origin", "https://example.com/repo.git"],
    );
    std::fs::write(sym_dir.join("a"), "a").unwrap();
    native(&sym_dir, &["add", "."]);
    native(&sym_dir, &["commit", "-m", "init"]);
    native(
        &sym_dir,
        &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
    );
    let http_sym = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let mut data = test_data(vfs_sym);
    data.http_client = http_sym.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            let msg = "";
            try { Repository.open("/repo").push("origin", "alias"); }
            catch (e) { msg = String(e); }
            assert(msg.includes("symbolic local branch aliases"));
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http_sym.get_count.load(Ordering::SeqCst), 0);

    // 4. Server-side pre-receive hook rejection: returns error and leaves local tracking ref untouched.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook_upstream = bare_upstream();
        let hook = hook_upstream.path().join("hooks/pre-receive");
        std::fs::write(&hook, "#!/bin/sh\necho 'hook blocked' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let http_hook = Arc::new(PushServer::new(
            hook_upstream.path().to_owned(),
            PushAuthMode::None,
        ));
        let vfs_hook = Vfs::tempdir().unwrap();
        let mut data = test_data(vfs_hook.clone());
        data.http_client = http_hook;
        run_source(
            r#"
            import { Repository } from "submilli:git";
            import * as fs from "submilli:fs";
            function main(): void {
                const repo = Repository.init("/repo");
                repo.addRemote("origin", "https://example.com/repo.git");
                fs.writeText("/repo/x.txt", "x\n");
                repo.add(["x.txt"]);
                repo.commit("blocked");
                let msg = "";
                try { repo.push(); }
                catch (e) { msg = String(e); }
                assert(msg.includes("remote rejected"));
            }
        "#,
            data,
        )
        .await;
        assert!(
            !vfs_hook
                .root()
                .join("repo/.git/refs/remotes/origin/main")
                .exists(),
            "rejected push must not create remote-tracking ref"
        );
    }
}

#[tokio::test]
async fn push_fuel_exhaustion_aborts_before_post() {
    let upstream = bare_upstream();
    let vfs = Vfs::tempdir().unwrap();
    let repo_dir = vfs.root().join("repo");
    std::fs::create_dir(&repo_dir).unwrap();
    native(&repo_dir, &["init", "-q", "-b", "main"]);
    native(&repo_dir, &["config", "user.name", "Fuel"]);
    native(&repo_dir, &["config", "user.email", "fuel@example.com"]);
    native(
        &repo_dir,
        &["remote", "add", "origin", "https://example.com/repo.git"],
    );
    // Write a 1 MB payload so pack generation charges substantial fuel.
    std::fs::write(repo_dir.join("big.bin"), vec![b'z'; 1_000_000]).unwrap();
    native(&repo_dir, &["add", "."]);
    native(&repo_dir, &["commit", "-q", "-m", "big"]);

    let source = r#"
        import { Repository } from "submilli:git";
        function main(): void {
            Repository.open("/repo").push();
        }
    "#;

    // Measure fuel on a disposable upstream.
    let measure_upstream = bare_upstream();
    let mut measure_data = test_data(vfs.clone());
    measure_data.http_client = Arc::new(PushServer::new(
        measure_upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let needed = host_fuel_of(source, measure_data).await;

    // Run against fresh upstream with a quarter of the required fuel: must trap OutOfFuel before POST.
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let mut data = test_data(vfs);
    data.http_client = http.clone();
    let (outcome, host_fuel) = run_program(source, data, needed / 4).await;
    assert_eq!(
        outcome.unwrap_err().downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::OutOfFuel)
    );
    assert!(host_fuel <= needed / 4, "{host_fuel} vs {}", needed / 4);
    assert_eq!(
        http.post_count.load(Ordering::SeqCst),
        0,
        "fuel exhaustion must abort before POST /git-receive-pack"
    );
}

#[tokio::test]
async fn push_slash_branches_and_tracking_ref_df_conflicts_are_caught_before_network() {
    let upstream = bare_upstream();
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();

    // 1. Pushing a slash branch `feature/foo` succeeds.
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const repo = Repository.init("/repo");
            repo.addRemote("origin", "https://example.com/repo.git");
            fs.writeText("/repo/a.txt", "a\n");
            repo.add(["a.txt"]);
            repo.commit("init");
            repo.createBranch("feature/foo");
            const r = repo.push("origin", "feature/foo");
            assert(r.branch === "feature/foo");
            assert(r.previous === undefined);
            assert(!r.upToDate);
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http.get_count.load(Ordering::SeqCst), 1);
    assert_eq!(http.post_count.load(Ordering::SeqCst), 1);

    // 2. Pushing `feature` when loose `refs/remotes/origin/feature/foo` exists fails BEFORE network.
    // Remove the local `feature/foo` branch so local `refs/heads/feature` can be created while
    // `refs/remotes/origin/feature/foo` remains as a loose remote-tracking ref.
    let local_repo = vfs.root().join("repo");
    native(&local_repo, &["branch", "-D", "feature/foo"]);
    let http_df_loose = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let mut data = test_data(vfs.clone());
    data.http_client = http_df_loose.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.open("/repo");
            repo.createBranch("feature");
            let msg = "";
            try { repo.push("origin", "feature"); }
            catch (e) { msg = String(e); }
            assert(msg.includes("cannot update remote-tracking branch"));
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http_df_loose.get_count.load(Ordering::SeqCst), 0);
    assert_eq!(http_df_loose.post_count.load(Ordering::SeqCst), 0);

    // 3. Pushing `topic/sub` when packed `refs/remotes/origin/topic` exists fails BEFORE network.
    let head = String::from_utf8(native(&local_repo, &["rev-parse", "HEAD"])).unwrap();
    native(
        &local_repo,
        &["update-ref", "refs/remotes/origin/topic", head.trim()],
    );
    native(&local_repo, &["pack-refs", "--all"]);
    let http_df_packed = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let mut data = test_data(vfs.clone());
    data.http_client = http_df_packed.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.open("/repo");
            repo.createBranch("topic/sub");
            let msg = "";
            try { repo.push("origin", "topic/sub"); }
            catch (e) { msg = String(e); }
            assert(msg.includes("cannot update remote-tracking branch"));
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http_df_packed.get_count.load(Ordering::SeqCst), 0);
    assert_eq!(http_df_packed.post_count.load(Ordering::SeqCst), 0);

    // 4. Pushing `main` to a remote `other` when packed `refs/remotes/other` exists fails BEFORE network.
    native(
        &local_repo,
        &["remote", "add", "other", "https://example.com/other.git"],
    );
    native(
        &local_repo,
        &["update-ref", "refs/remotes/other", head.trim()],
    );
    native(&local_repo, &["pack-refs", "--all"]);
    let http_df_remote = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let mut data = test_data(vfs);
    data.http_client = http_df_remote.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            let msg = "";
            try { Repository.open("/repo").push("other", "main"); }
            catch (e) { msg = String(e); }
            assert(msg.includes("cannot update remote-tracking branch"));
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http_df_remote.get_count.load(Ordering::SeqCst), 0);
    assert_eq!(http_df_remote.post_count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn push_refuses_remote_without_report_status_before_post() {
    struct NoReportStatusServer {
        post_count: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl HttpClient for NoReportStatusServer {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body_out: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            if request.method == "POST" {
                self.post_count.fetch_add(1, Ordering::SeqCst);
                panic!("POST must not be sent when remote lacks report-status");
            }
            // Valid empty-repo receive-pack advertisement omitting `report-status`.
            let line = b"0000000000000000000000000000000000000000 capabilities^{}\0side-band-64k\n";
            let mut adv = b"001f# service=git-receive-pack\n0000".to_vec();
            adv.extend_from_slice(format!("{:04x}", line.len() + 4).as_bytes());
            adv.extend_from_slice(line);
            adv.extend_from_slice(b"0000");
            body_out.write_all(&adv).unwrap();
            Ok(crate::stdlib::http::transport::HttpResponse {
                status: 200,
                status_text: "OK".into(),
                headers: vec![(
                    "content-type".into(),
                    "application/x-git-receive-pack-advertisement".into(),
                )],
                body: Vec::new(),
                final_url: request.url.clone(),
            })
        }
        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    let http = Arc::new(NoReportStatusServer {
        post_count: std::sync::atomic::AtomicUsize::new(0),
    });
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs);
    data.http_client = http.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const repo = Repository.init("/repo");
            repo.addRemote("origin", "https://example.com/repo.git");
            fs.writeText("/repo/a.txt", "a\n");
            repo.add(["a.txt"]);
            repo.commit("init");
            let msg = "";
            try { repo.push(); }
            catch (e) { msg = String(e); }
            assert(msg.includes("report-status"));
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http.post_count.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn push_with_read_only_token_fails_cleanly_on_post_401_without_retrying() {
    struct ReadOnlyTokenServer {
        repo: std::path::PathBuf,
        get_attempts: std::sync::atomic::AtomicUsize,
        post_attempts: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl HttpClient for ReadOnlyTokenServer {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body_out: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            let has_auth = request
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));
            if request.method == "GET" {
                self.get_attempts.fetch_add(1, Ordering::SeqCst);
                if !has_auth {
                    return Ok(crate::stdlib::http::transport::HttpResponse {
                        status: 401,
                        status_text: "Unauthorized".into(),
                        headers: Vec::new(),
                        body: Vec::new(),
                        final_url: request.url.clone(),
                    });
                }
                let mut body = b"001f# service=git-receive-pack\n0000".to_vec();
                body.extend(native(
                    &self.repo,
                    &["receive-pack", "--stateless-rpc", "--advertise-refs", "."],
                ));
                body_out.write_all(&body).unwrap();
                return Ok(crate::stdlib::http::transport::HttpResponse {
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![(
                        "content-type".into(),
                        "application/x-git-receive-pack-advertisement".into(),
                    )],
                    body: Vec::new(),
                    final_url: request.url.clone(),
                });
            }
            self.post_attempts.fetch_add(1, Ordering::SeqCst);
            assert!(
                has_auth,
                "POST should carry pre-authenticated header after GET 401 retry"
            );
            Ok(crate::stdlib::http::transport::HttpResponse {
                status: 401,
                status_text: "Unauthorized".into(),
                headers: Vec::new(),
                body: Vec::new(),
                final_url: request.url.clone(),
            })
        }
        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    let upstream = bare_upstream();
    let http = Arc::new(ReadOnlyTokenServer {
        repo: upstream.path().to_owned(),
        get_attempts: std::sync::atomic::AtomicUsize::new(0),
        post_attempts: std::sync::atomic::AtomicUsize::new(0),
    });
    let secret = Arc::new(Token(std::sync::atomic::AtomicU64::new(0)));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();
    data.secret_provider = secret;
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const repo = Repository.init("/repo");
            repo.addRemote("origin", "https://example.com/repo.git");
            fs.writeText("/repo/a.txt", "a\n");
            repo.add(["a.txt"]);
            repo.commit("init");
            let msg = "";
            try { repo.push(); }
            catch (e) { msg = String(e); }
            assert(msg.includes("401"));
            assert(!msg.includes("host-only-token"));
        }
    "#,
        data,
    )
    .await;
    assert_eq!(http.get_attempts.load(Ordering::SeqCst), 2);
    assert_eq!(http.post_attempts.load(Ordering::SeqCst), 1);
    assert!(
        !vfs.root()
            .join("repo/.git/refs/remotes/origin/main")
            .exists()
    );
}

#[tokio::test]
async fn push_settles_result_when_fuel_runs_out_after_post() {
    let upstream = bare_upstream();
    let vfs = Vfs::tempdir().unwrap();
    let repo_dir = vfs.root().join("repo");
    std::fs::create_dir(&repo_dir).unwrap();
    native(&repo_dir, &["init", "-q", "-b", "main"]);
    native(&repo_dir, &["config", "user.name", "Fuel"]);
    native(&repo_dir, &["config", "user.email", "fuel@example.com"]);
    native(
        &repo_dir,
        &["remote", "add", "origin", "https://example.com/repo.git"],
    );
    std::fs::write(repo_dir.join("small.txt"), "hello\n").unwrap();
    native(&repo_dir, &["add", "."]);
    native(&repo_dir, &["commit", "-q", "-m", "small"]);

    // Probe total fuel for `push()` on a fresh upstream, then give slightly less
    // than total so pack build succeeds (before_effect runs) while publish/encoding
    // drains the store to 0; the push must still succeed and return its value
    // (or trap only at the next guest instruction after push() returns).
    let source = r#"
        import { Repository } from "submilli:git";
        function main(): string {
            const res = Repository.open("/repo").push();
            return res.branch + ":" + String(res.upToDate);
        }
    "#;
    let probe_upstream = bare_upstream();
    let mut probe_data = test_data(vfs.clone());
    probe_data.http_client = Arc::new(PushServer::new(
        probe_upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let total = host_fuel_of(source, probe_data).await;

    // Trim just enough fuel (~200 fuel) so `encode_json` hits 0 remaining fuel
    // after `POST` + `publish` settle. `fuel::settle_result` lets `push()` finish
    // marshalling without discarding the remote push; the run then traps on the
    // following guest bytecode (`res.branch + ...`).
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();
    let (outcome, _) = run_program(source, data, total.saturating_sub(200)).await;
    assert_eq!(http.post_count.load(Ordering::SeqCst), 1);
    assert!(
        vfs.root()
            .join("repo/.git/refs/remotes/origin/main")
            .exists(),
        "local tracking ref must be published once POST succeeded"
    );
    // Remote received the commit; run either returned cleanly or trapped only after push().
    assert!(
        outcome.is_ok()
            || outcome
                .as_ref()
                .unwrap_err()
                .downcast_ref::<wasmtime::Trap>()
                == Some(&wasmtime::Trap::OutOfFuel)
    );
}

fn run_fast_import(repo: &std::path::Path, script: &str) {
    use std::io::Write as _;
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .arg("fast-import")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "fast-import failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn bare_upstream_with_commits(count: usize) -> tempfile::TempDir {
    let dir = bare_upstream();
    let mut script = String::new();
    for i in 1..=count {
        let msg = format!("c{i}\n");
        let body = format!("v{i}\n");
        script.push_str(&format!(
            "commit refs/heads/main\nmark :{i}\ncommitter Upstream <upstream@example.com> {} +0000\ndata {}\n{msg}",
            1_700_000_000 + i,
            msg.len(),
        ));
        if i > 1 {
            script.push_str(&format!("from :{}\n", i - 1));
        }
        script.push_str(&format!(
            "M 100644 inline count.txt\ndata {}\n{body}",
            body.len(),
        ));
    }
    run_fast_import(dir.path(), &script);
    dir
}

fn append_upstream_commits(bare: &std::path::Path, extra: usize) {
    let parent = String::from_utf8(native(bare, &["rev-parse", "refs/heads/main"]))
        .unwrap()
        .trim()
        .to_owned();
    let mut script = String::new();
    for i in 1..=extra {
        let msg = format!("extra-{i}\n");
        let body = format!("extra-v{i}\n");
        script.push_str(&format!(
            "commit refs/heads/main\nmark :{i}\ncommitter Upstream <upstream@example.com> {} +0000\ndata {}\n{msg}",
            1_700_010_000 + i,
            msg.len(),
        ));
        if i == 1 {
            script.push_str(&format!("from {parent}\n"));
        } else {
            script.push_str(&format!("from :{}\n", i - 1));
        }
        script.push_str(&format!(
            "M 100644 inline count.txt\ndata {}\n{body}",
            body.len(),
        ));
    }
    run_fast_import(bare, &script);
}

#[tokio::test]
async fn shallow_clone_fetch_pull_unshallow_and_push() {
    let upstream = bare_upstream_with_commits(60);
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();

    // 1. Default clone uses depth 50; `{ depth: 5 }` caps to 5; `{ shallow: false }` fetches all 60.
    // 2. `fetch(..., { shallow: false })` unshallows an existing shallow clone even with no new commits.
    // 3. `fetch(..., { depth: 15 })` deepens a shallow clone from 5 to 15.
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const defRepo = Repository.clone("https://example.com/repo.git", "/default");
            assert(defRepo.log({ limit: 100 }).commits.length === 50);
            assert(defRepo.log({ limit: 1 }).commits[0].message === "c60\n");

            defRepo.fetch("origin", "main", { shallow: false });
            assert(defRepo.log({ limit: 100 }).commits.length === 60);

            const small = Repository.clone("https://example.com/repo.git", "/small", { depth: 5 });
            assert(small.log({ limit: 100 }).commits.length === 5);
            small.fetch("origin", "main", { depth: 15 });
            assert(small.log({ limit: 100 }).commits.length === 15);

            const full = Repository.clone("https://example.com/repo.git", "/full", { shallow: false });
            assert(full.log({ limit: 100 }).commits.length === 60);
        }
    "#,
        data,
    )
    .await;
    assert!(
        !vfs.root().join("default/.git/shallow").exists(),
        "unshallow must remove .git/shallow"
    );
    assert!(
        vfs.root().join("small/.git/shallow").exists(),
        "shallow clone must retain .git/shallow"
    );
    assert!(
        !vfs.root().join("full/.git/shallow").exists(),
        "non-shallow clone must not create .git/shallow"
    );

    // 4. Advance upstream by 2 commits, pull into shallow `/small`, then commit & push from shallow clone.
    append_upstream_commits(upstream.path(), 2);
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const small = Repository.open("/small");
            const pulled = small.pull("origin", "main", { depth: 15 });
            assert(pulled.previous !== pulled.current);
            assert(small.log({ limit: 1 }).commits[0].message === "extra-2\n");

            fs.writeText("/small/count.txt", "from-shallow\n");
            small.add(["count.txt"]);
            const pushedId = small.commit("shallow push");
            const pushed = small.push("origin", "main");
            assert(pushed.current === pushedId);
            assert(!pushed.upToDate);
        }
    "#,
        data,
    )
    .await;
    let tip_msg = String::from_utf8(native(
        upstream.path(),
        &["log", "-1", "--format=%s", "refs/heads/main"],
    ))
    .unwrap();
    assert_eq!(tip_msg.trim(), "shallow push");
    native(&vfs.root().join("default"), &["fsck", "--full"]);
    native(&vfs.root().join("full"), &["fsck", "--full"]);
}

#[tokio::test]
async fn shallow_pull_across_boundary_suggests_deeper_or_non_shallow_fetch() {
    let upstream = bare_upstream_with_commits(10);
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.clone("https://example.com/repo.git", "/repo", { depth: 2 });
            assert(repo.log({ limit: 20 }).commits.length === 2);
        }
    "#,
        data,
    )
    .await;

    // Advance upstream further than `depth: 2` so pulling with `depth: 2` disconnects history.
    append_upstream_commits(upstream.path(), 5);
    let mut data = test_data(vfs.clone());
    data.http_client = http;
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.open("/repo");
            let caught = "";
            try {
                repo.pull("origin", "main", { depth: 2 });
            } catch (e) {
                caught = (e as Error).message;
            }
            assert(caught.includes("shallow boundary"));
            assert(caught.includes("shallow: false"));

            const pulled = repo.pull("origin", "main", { depth: 10 });
            assert(pulled.previous !== pulled.current);
            assert(repo.log({ limit: 1 }).commits[0].message === "extra-5\n");
        }
    "#,
        data,
    )
    .await;
}

#[tokio::test]
async fn shallow_and_depth_options_validate_inputs() {
    assert_eq!(
        fetch_depth("clone", &serde_json::json!({})).unwrap(),
        FetchDepth::Default
    );
    assert_eq!(
        fetch_depth("clone", &serde_json::json!({"shallow": true})).unwrap(),
        FetchDepth::Shallow(DEFAULT_SHALLOW_DEPTH)
    );
    assert_eq!(
        fetch_depth("clone", &serde_json::json!({"shallow": true, "depth": 3})).unwrap(),
        FetchDepth::Shallow(std::num::NonZeroU32::new(3).unwrap())
    );
    assert_eq!(
        fetch_depth("clone", &serde_json::json!({"depth": 50.0})).unwrap(),
        FetchDepth::Shallow(DEFAULT_SHALLOW_DEPTH)
    );
    assert_eq!(
        fetch_depth("fetch", &serde_json::json!({"shallow": false})).unwrap(),
        FetchDepth::Full
    );
    for invalid in [
        serde_json::json!({"depth": 0}),
        serde_json::json!({"depth": -1}),
        serde_json::json!({"depth": 1.5}),
        serde_json::json!({"depth": i32::MAX}),
        serde_json::json!({"depth": null}),
        serde_json::json!({"shallow": false, "depth": 5}),
        serde_json::json!({"shallow": "false"}),
        serde_json::json!(42),
    ] {
        assert!(
            fetch_depth("clone", &invalid).is_err(),
            "expected error for {invalid}"
        );
    }

    // Invalid clone options (including JS non-finite numbers) fail before creating destination.
    let vfs = Vfs::tempdir().unwrap();
    let data = test_data(vfs.clone());
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            for (const bad of [{ depth: 0 }, { depth: Infinity }, { depth: NaN }, { depth: 1.5 }]) {
                let err = "";
                try {
                    Repository.clone("https://example.com/repo.git", "/bad", bad);
                } catch (e) {
                    err = (e as Error).message;
                }
                assert(err.includes("options.depth"), err);
            }

            let err2 = "";
            try {
                Repository.clone("https://example.com/repo.git", "/bad", { shallow: false, depth: 5 });
            } catch (e) {
                err2 = (e as Error).message;
            }
            assert(err2.includes("cannot be combined"), err2);
        }
    "#,
        data,
    )
    .await;
    assert!(
        !vfs.root().join("bad").exists(),
        "invalid clone options must fail before creating destination directory"
    );
}

#[tokio::test]
async fn default_fetch_and_pull_preserve_existing_repo_history_mode() {
    let upstream = bare_upstream_with_commits(60);
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http.clone();

    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            // Full clone + plain fetch stays full.
            const full = Repository.clone("https://example.com/repo.git", "/full", { shallow: false });
            assert(full.log({ limit: 100 }).commits.length === 60);
            full.fetch();
            assert(full.log({ limit: 100 }).commits.length === 60);

            // Empty init + plain fetch uses default shallow depth (50).
            const empty = Repository.init("/empty");
            empty.addRemote("origin", "https://example.com/repo.git");
            empty.fetch();
            assert(empty.log({ ref: "refs/remotes/origin/main", limit: 100 }).commits.length === 50);

            // Explicit shallow clone with depth 5.
            const shallow = Repository.clone("https://example.com/repo.git", "/shallow", { depth: 5 });
            assert(shallow.log({ limit: 100 }).commits.length === 5);
        }
    "#,
        data,
    )
    .await;
    assert!(!vfs.root().join("full/.git/shallow").exists());
    assert!(vfs.root().join("empty/.git/shallow").exists());
    assert!(vfs.root().join("shallow/.git/shallow").exists());

    // Advance upstream by 10 commits: plain pull on full stays full, and plain pull on shallow
    // preserves the existing shallow boundary so fast-forward succeeds without cutting history.
    append_upstream_commits(upstream.path(), 10);
    let mut data = test_data(vfs.clone());
    data.http_client = http;
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const full = Repository.open("/full");
            full.pull();
            assert(full.log({ limit: 100 }).commits.length === 70);

            const shallow = Repository.open("/shallow");
            const pulled = shallow.pull();
            assert(pulled.previous !== pulled.current);
            assert(shallow.log({ limit: 100 }).commits.length === 15);
            assert(shallow.log({ limit: 1 }).commits[0].message === "extra-10\n");
        }
    "#,
        data,
    )
    .await;
    assert!(!vfs.root().join("full/.git/shallow").exists());
    assert!(vfs.root().join("shallow/.git/shallow").exists());
    native(&vfs.root().join("full"), &["fsck", "--full"]);
}

#[tokio::test]
async fn multi_branch_shallow_clone_fetch_deepen_and_unshallow() {
    let upstream = bare_upstream_with_commits(12);
    // Add a second branch diverging from main~4 with 4 commits of its own.
    let base = String::from_utf8(native(upstream.path(), &["rev-parse", "refs/heads/main~4"]))
        .unwrap()
        .trim()
        .to_owned();
    let mut script = String::new();
    for i in 1..=4 {
        let msg = format!("feat-{i}\n");
        let body = format!("feat-v{i}\n");
        script.push_str(&format!(
            "commit refs/heads/feature\nmark :{i}\ncommitter Upstream <upstream@example.com> {} +0000\ndata {}\n{msg}",
            1_700_020_000 + i,
            msg.len(),
        ));
        if i == 1 {
            script.push_str(&format!("from {base}\n"));
        } else {
            script.push_str(&format!("from :{}\n", i - 1));
        }
        script.push_str(&format!(
            "M 100644 inline feat.txt\ndata {}\n{body}",
            body.len(),
        ));
    }
    run_fast_import(upstream.path(), &script);

    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http;
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.clone("https://example.com/repo.git", "/multi", { depth: 2 });
            assert(repo.log({ ref: "refs/remotes/origin/main", limit: 20 }).commits.length === 2);
            assert(repo.log({ ref: "refs/remotes/origin/feature", limit: 20 }).commits.length === 2);

            repo.fetch("origin", undefined, { depth: 5 });
            assert(repo.log({ ref: "refs/remotes/origin/main", limit: 20 }).commits.length === 5);
            assert(repo.log({ ref: "refs/remotes/origin/feature", limit: 20 }).commits.length === 5);

            repo.fetch("origin", undefined, { shallow: false });
            assert(repo.log({ ref: "refs/remotes/origin/main", limit: 20 }).commits.length === 12);
            assert(repo.log({ ref: "refs/remotes/origin/feature", limit: 20 }).commits.length === 12);
        }
    "#,
        data,
    )
    .await;
    assert!(!vfs.root().join("multi/.git/shallow").exists());
    native(&vfs.root().join("multi"), &["fsck", "--full"]);
}

#[tokio::test]
async fn shallow_fetch_surfaces_actionable_error_when_remote_lacks_shallow_capability() {
    struct NoShallowServer {
        repo: std::path::PathBuf,
    }
    #[async_trait::async_trait]
    impl HttpClient for NoShallowServer {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body_out: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            use std::io::Write as _;
            let (body, content_type) = if request.method == "GET" {
                let raw = native(
                    &self.repo,
                    &["upload-pack", "--stateless-rpc", "--advertise-refs", "."],
                );
                // Strip `shallow` and `deepen*` capability tokens from the first ref pkt-line.
                let mut cursor = std::io::Cursor::new(raw.as_slice());
                let mut rebuilt = b"001e# service=git-upload-pack\n0000".to_vec();
                let mut first = true;
                loop {
                    let mut len_buf = [0u8; 4];
                    if std::io::Read::read_exact(&mut cursor, &mut len_buf).is_err() {
                        break;
                    }
                    let len =
                        usize::from_str_radix(std::str::from_utf8(&len_buf).unwrap(), 16).unwrap();
                    if len == 0 {
                        rebuilt.extend_from_slice(b"0000");
                        continue;
                    }
                    let mut payload = vec![0u8; len - 4];
                    std::io::Read::read_exact(&mut cursor, &mut payload).unwrap();
                    if first {
                        first = false;
                        if let Some(nul) = payload.iter().position(|&b| b == 0) {
                            let head = &payload[..=nul];
                            let caps = payload[nul + 1..]
                                .strip_suffix(b"\n")
                                .unwrap_or(&payload[nul + 1..]);
                            let filtered: Vec<&[u8]> = caps
                                .split(|&b| b == b' ')
                                .filter(|cap| *cap != b"shallow" && !cap.starts_with(b"deepen"))
                                .collect();
                            let mut line = head.to_vec();
                            line.extend_from_slice(&filtered.join(&b' '));
                            line.push(b'\n');
                            payload = line;
                        }
                    }
                    rebuilt.extend_from_slice(format!("{:04x}", payload.len() + 4).as_bytes());
                    rebuilt.extend_from_slice(&payload);
                }
                (rebuilt, "application/x-git-upload-pack-advertisement")
            } else {
                let mut child = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&self.repo)
                    .args(["upload-pack", "--stateless-rpc", "."])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(&request.body)
                    .unwrap();
                let output = child.wait_with_output().unwrap();
                assert!(output.status.success());
                (output.stdout, "application/x-git-upload-pack-result")
            };
            body_out.write_all(&body).unwrap();
            Ok(crate::stdlib::http::transport::HttpResponse {
                status: 200,
                status_text: "OK".into(),
                headers: vec![("content-type".into(), content_type.into())],
                body: Vec::new(),
                final_url: request.url.clone(),
            })
        }
        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    let upstream = bare_upstream_with_commits(3);
    let http = Arc::new(NoShallowServer {
        repo: upstream.path().to_owned(),
    });
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs);
    data.http_client = http;
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            let caught = "";
            try {
                Repository.clone("https://example.com/repo.git", "/repo");
            } catch (e) {
                caught = (e as Error).message;
            }
            assert(caught.includes("does not support shallow fetch"), caught);
            assert(caught.includes("shallow: false"), caught);

            const repo = Repository.clone("https://example.com/repo.git", "/repo", { shallow: false });
            assert(repo.log({ limit: 10 }).commits.length === 3);
        }
    "#,
        data,
    )
    .await;

    // An already-shallow repo fetching from a remote without `shallow` support must NOT
    // suggest `{ shallow: false }` (which fails the same way).
    let shallow_vfs = Vfs::tempdir().unwrap();
    let mut shallow_data = test_data(shallow_vfs.clone());
    shallow_data.http_client = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            Repository.clone("https://example.com/repo.git", "/repo", { depth: 1 });
        }
    "#,
        shallow_data,
    )
    .await;
    let mut no_shallow_data = test_data(shallow_vfs);
    no_shallow_data.http_client = Arc::new(NoShallowServer {
        repo: upstream.path().to_owned(),
    });
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            let caught = "";
            try {
                Repository.open("/repo").fetch("origin", "main", { shallow: false });
            } catch (e) {
                caught = (e as Error).message;
            }
            assert(caught.includes("does not support shallow repositories"), caught);
            assert(!caught.includes("retry with { shallow: false }"), caught);
        }
    "#,
        no_shallow_data,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn async_fetch_and_push_keep_single_threaded_executor_responsive() {
    struct GatedServer {
        inner: Arc<PushServer>,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl crate::runtime::HttpClient for GatedServer {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }

        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            self.entered.notify_one();
            self.release.notified().await;
            self.inner.send_without_redirects_to(request, body).await
        }

        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    let upstream = bare_upstream();
    let vfs = Vfs::tempdir().unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let server = Arc::new(GatedServer {
        inner: Arc::new(PushServer::new(
            upstream.path().to_owned(),
            PushAuthMode::None,
        )),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });

    let mut data = test_data(vfs.clone());
    data.http_client = server.clone();

    let source = r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            const repo = Repository.init("/repo");
            repo.addRemote("origin", "https://example.com/repo.git");
            fs.writeText("/repo/hello.txt", "hello\n");
            repo.add(["hello.txt"]);
            repo.commit("init");
            const pushed = repo.push();
            assert(pushed.branch === "main" && !pushed.upToDate);
            const fetched = repo.fetch();
            assert(fetched.branches.includes("main"));
        }
    "#;

    let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ticks_driver = Arc::clone(&ticks);
    let entered_driver = Arc::clone(&entered);
    let release_driver = Arc::clone(&release);

    // On a single-threaded Tokio executor, this sibling task can only advance
    // if every Git HTTP request awaits natively without blocking the thread.
    let driver = tokio::spawn(async move {
        // Expect 3 or 4 HTTP calls: push GET, push POST, fetch GET (and optional fetch POST).
        loop {
            entered_driver.notified().await;
            for _ in 0..5 {
                ticks_driver.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
            }
            release_driver.notify_one();
        }
    });

    tokio::time::timeout(std::time::Duration::from_secs(10), run_source(source, data))
        .await
        .expect("push + fetch must complete without deadlocking current_thread executor");
    driver.abort();
    assert!(ticks.load(Ordering::SeqCst) >= 15);
}

#[tokio::test]
async fn concurrent_network_fetches_exceed_blocking_worker_cap_without_deadlock() {
    // 6 concurrent fetches > 4 blocking worker permits in `executor::WORKERS`.
    // If either GET or POST network I/O held a blocking permit, the 6-party barrier would deadlock.
    const CONCURRENCY: usize = 6;

    struct BarrierGitServer {
        repo: std::path::PathBuf,
        get_barrier: Arc<tokio::sync::Barrier>,
        post_barrier: Arc<tokio::sync::Barrier>,
    }

    #[async_trait::async_trait]
    impl crate::runtime::HttpClient for BarrierGitServer {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }

        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            if request.method == "GET" {
                self.get_barrier.wait().await;
            } else if request.method == "POST" {
                self.post_barrier.wait().await;
            }
            let inner = GitServer {
                repo: self.repo.clone(),
                authentication: false,
                oversized_response: false,
            };
            inner.send_without_redirects_to(request, body).await
        }

        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    let upstream = tempfile::tempdir().unwrap();
    native(upstream.path(), &["init", "-q", "-b", "main"]);
    native(upstream.path(), &["config", "user.name", "Upstream"]);
    native(
        upstream.path(),
        &["config", "user.email", "upstream@example.com"],
    );
    std::fs::write(upstream.path().join("README.md"), "hello\n").unwrap();
    native(upstream.path(), &["add", "."]);
    native(upstream.path(), &["commit", "-q", "-m", "initial"]);

    let get_barrier = Arc::new(tokio::sync::Barrier::new(CONCURRENCY));
    let post_barrier = Arc::new(tokio::sync::Barrier::new(CONCURRENCY));
    let server = Arc::new(BarrierGitServer {
        repo: upstream.path().to_owned(),
        get_barrier,
        post_barrier,
    });

    let mut handles = Vec::with_capacity(CONCURRENCY);
    for idx in 0..CONCURRENCY {
        let server = Arc::clone(&server);
        handles.push(tokio::spawn(async move {
            let vfs = Vfs::tempdir().unwrap();
            let mut data = test_data(vfs);
            data.http_client = server;
            let source = format!(
                r#"
                import {{ Repository }} from "submilli:git";
                function main(): void {{
                    const repo = Repository.init("/repo-{idx}");
                    repo.addRemote("origin", "https://example.com/repo.git");
                    const res = repo.fetch("origin", "main");
                    assert(res.branches.includes("main"));
                }}
                "#
            );
            run_source(&source, data).await;
        }));
    }

    tokio::time::timeout(std::time::Duration::from_secs(15), async move {
        for handle in handles {
            handle.await.unwrap();
        }
    })
    .await
    .expect(
        "6 concurrent network fetches must all reach both GET and POST barriers simultaneously",
    );
}

#[tokio::test]
async fn local_operations_proceed_while_network_fetches_wait_for_remote() {
    const SLOW_FETCHES: usize = 5;

    struct HoldingServer {
        repo: std::path::PathBuf,
        hold_method: &'static str,
        arrived: Arc<std::sync::atomic::AtomicUsize>,
        all_arrived: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }

    #[async_trait::async_trait]
    impl crate::runtime::HttpClient for HoldingServer {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }

        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            if request.method == self.hold_method {
                let released = self.release.notified();
                tokio::pin!(released);
                released.as_mut().enable();
                let count = self.arrived.fetch_add(1, Ordering::SeqCst) + 1;
                if count == SLOW_FETCHES {
                    self.all_arrived.notify_waiters();
                }
                released.await;
            }
            let inner = GitServer {
                repo: self.repo.clone(),
                authentication: false,
                oversized_response: false,
            };
            inner.send_without_redirects_to(request, body).await
        }

        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    let upstream = tempfile::tempdir().unwrap();
    native(upstream.path(), &["init", "-q", "-b", "main"]);
    native(upstream.path(), &["config", "user.name", "Upstream"]);
    native(
        upstream.path(),
        &["config", "user.email", "upstream@example.com"],
    );
    std::fs::write(upstream.path().join("README.md"), "hello\n").unwrap();
    native(upstream.path(), &["add", "."]);
    native(upstream.path(), &["commit", "-q", "-m", "initial"]);

    for hold_method in ["GET", "POST"] {
        let arrived = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let all_arrived = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let server = Arc::new(HoldingServer {
            repo: upstream.path().to_owned(),
            hold_method,
            arrived: Arc::clone(&arrived),
            all_arrived: Arc::clone(&all_arrived),
            release: Arc::clone(&release),
        });

        let mut fetches = Vec::with_capacity(SLOW_FETCHES);
        for idx in 0..SLOW_FETCHES {
            let server = Arc::clone(&server);
            fetches.push(tokio::spawn(async move {
                let vfs = Vfs::tempdir().unwrap();
                let mut data = test_data(vfs);
                data.http_client = server;
                let source = format!(
                    r#"
                    import {{ Repository }} from "submilli:git";
                    function main(): void {{
                        const repo = Repository.init("/slow-{idx}");
                        repo.addRemote("origin", "https://example.com/repo.git");
                        repo.fetch("origin", "main");
                    }}
                    "#
                );
                run_source(&source, data).await;
            }));
        }

        // Wait until all 5 network fetches are concurrently stalled awaiting HTTPS.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while arrived.load(Ordering::SeqCst) < SLOW_FETCHES {
                let notified = all_arrived.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if arrived.load(Ordering::SeqCst) >= SLOW_FETCHES {
                    break;
                }
                notified.await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("all 5 slow fetches should arrive at HTTP {hold_method}"));

        // Local operations on another repository must complete immediately while
        // all 5 network fetches remain in-flight.
        let local_vfs = Vfs::tempdir().unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run_source(
                r#"
                import { Repository } from "submilli:git";
                import * as fs from "submilli:fs";
                function main(): void {
                    const repo = Repository.init("/local");
                    fs.writeText("/local/file.txt", "ok\n");
                    repo.add(["file.txt"]);
                    repo.commit("local commit");
                    assert(repo.status().clean);
                }
                "#,
                test_data(local_vfs),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!("local git operations must not be starved by slow HTTP {hold_method} fetches")
        });

        release.notify_waiters();
        for handle in fetches {
            handle.await.unwrap();
        }
    }
}

#[tokio::test]
async fn cancelling_in_flight_async_push_drops_request_and_releases_resources() {
    struct StallOnPost {
        inner: PushServer,
        post_started: Arc<tokio::sync::Notify>,
        post_dropped: Arc<AtomicBool>,
        saw_auth_on_post: Arc<AtomicBool>,
    }

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl crate::runtime::HttpClient for StallOnPost {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }

        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            if request.method == "POST" {
                let has_auth = request
                    .headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
                self.saw_auth_on_post.store(has_auth, Ordering::SeqCst);
                let _flag = DropFlag(Arc::clone(&self.post_dropped));
                self.post_started.notify_one();
                std::future::pending::<()>().await;
            }
            self.inner.send_without_redirects_to(request, body).await
        }

        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    let upstream = bare_upstream();
    let vfs = Vfs::tempdir().unwrap();
    let repo_dir = vfs.root().join("repo");
    std::fs::create_dir(&repo_dir).unwrap();
    native(&repo_dir, &["init", "-q", "-b", "main"]);
    native(&repo_dir, &["config", "user.name", "Cancel"]);
    native(&repo_dir, &["config", "user.email", "cancel@example.com"]);
    native(
        &repo_dir,
        &["remote", "add", "origin", "https://example.com/repo.git"],
    );
    std::fs::write(repo_dir.join("a.txt"), "hello\n").unwrap();
    native(&repo_dir, &["add", "."]);
    native(&repo_dir, &["commit", "-q", "-m", "initial"]);

    let post_started = Arc::new(tokio::sync::Notify::new());
    let post_dropped = Arc::new(AtomicBool::new(false));
    let saw_auth_on_post = Arc::new(AtomicBool::new(false));
    let server = Arc::new(StallOnPost {
        inner: PushServer::new(upstream.path().to_owned(), PushAuthMode::Always),
        post_started: Arc::clone(&post_started),
        post_dropped: Arc::clone(&post_dropped),
        saw_auth_on_post: Arc::clone(&saw_auth_on_post),
    });

    let source = r#"
        import { Repository } from "submilli:git";
        function main(): void { Repository.open("/repo").push(); }
    "#;
    let compiled = crate::compile_script(source, "git.ts", crate::FileId(0), &[], &[]).unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = server;
    data.secret_provider = Arc::new(Token(std::sync::atomic::AtomicU64::new(0)));
    data.install_type_info(compiled.type_info.clone());

    let config = RuntimeConfig::default();
    let engine = config.engine().unwrap();
    let mut store = config.store_async(&engine, data).unwrap();
    crate::runtime::install_tenant_limits(&mut store);
    let module = wasmtime::Module::new(&engine, &compiled.wasm).unwrap();
    let mut linker = Linker::new(&engine);
    install_runtime_async(&mut linker, &mut store)
        .await
        .unwrap();
    let instance = linker.instantiate_async(&mut store, &module).await.unwrap();

    {
        let push_fut = dispatch_main_async(&mut store, &instance);
        tokio::pin!(push_fut);
        tokio::select! {
            result = &mut push_fut => panic!("push should have stalled on POST: {result:?}"),
            _ = post_started.notified() => {}
        }
        // Drop `push_fut` mid-POST to simulate caller cancellation.
    }

    assert!(
        saw_auth_on_post.load(Ordering::SeqCst),
        "POST should reuse auth established on 401 GET"
    );
    assert!(
        post_dropped.load(Ordering::SeqCst),
        "stalled POST HTTP future must be dropped immediately on cancellation"
    );
    store.data_mut().blocking_work.finish().await.unwrap();
    assert_eq!(store.data().tenant_limits.host_attached_bytes(), 0);

    // Repository lock must be released so follow-up operations succeed immediately.
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void { assert(Repository.open("/repo").status().clean); }
        "#,
        test_data(vfs),
    )
    .await;
}

#[tokio::test]
async fn cancelling_in_flight_async_fetch_drops_request_and_releases_resources() {
    struct StallFetchPost {
        inner: GitServer,
        post_started: Arc<tokio::sync::Notify>,
        post_dropped: Arc<AtomicBool>,
    }

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[async_trait::async_trait]
    impl crate::runtime::HttpClient for StallFetchPost {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }

        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            if request.method == "POST" {
                let _flag = DropFlag(Arc::clone(&self.post_dropped));
                self.post_started.notify_one();
                std::future::pending::<()>().await;
            }
            self.inner.send_without_redirects_to(request, body).await
        }

        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    let upstream = bare_upstream_with_commits(3);
    let vfs = Vfs::tempdir().unwrap();
    let repo_dir = vfs.root().join("repo");
    std::fs::create_dir(&repo_dir).unwrap();
    native(&repo_dir, &["init", "-q", "-b", "main"]);
    native(
        &repo_dir,
        &["remote", "add", "origin", "https://example.com/repo.git"],
    );

    let post_started = Arc::new(tokio::sync::Notify::new());
    let post_dropped = Arc::new(AtomicBool::new(false));
    let server = Arc::new(StallFetchPost {
        inner: GitServer {
            repo: upstream.path().to_owned(),
            authentication: false,
            oversized_response: false,
        },
        post_started: Arc::clone(&post_started),
        post_dropped: Arc::clone(&post_dropped),
    });

    let source = r#"
        import { Repository } from "submilli:git";
        function main(): void { Repository.open("/repo").fetch("origin", "main"); }
    "#;
    let compiled = crate::compile_script(source, "git.ts", crate::FileId(0), &[], &[]).unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = server;
    data.install_type_info(compiled.type_info.clone());

    let config = RuntimeConfig::default();
    let engine = config.engine().unwrap();
    let mut store = config.store_async(&engine, data).unwrap();
    crate::runtime::install_tenant_limits(&mut store);
    let module = wasmtime::Module::new(&engine, &compiled.wasm).unwrap();
    let mut linker = Linker::new(&engine);
    install_runtime_async(&mut linker, &mut store)
        .await
        .unwrap();
    let instance = linker.instantiate_async(&mut store, &module).await.unwrap();

    {
        let fetch_fut = dispatch_main_async(&mut store, &instance);
        tokio::pin!(fetch_fut);
        tokio::select! {
            result = &mut fetch_fut => panic!("fetch should have stalled on POST: {result:?}"),
            _ = post_started.notified() => {}
        }
        // Drop `fetch_fut` mid-POST to simulate caller cancellation.
    }

    assert!(
        post_dropped.load(Ordering::SeqCst),
        "stalled fetch POST HTTP future must be dropped immediately on cancellation"
    );
    store.data_mut().blocking_work.finish().await.unwrap();
    assert_eq!(store.data().tenant_limits.host_attached_bytes(), 0);
    assert!(
        !std::fs::read_dir(&repo_dir).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".git-submilli-")
        }),
        "stage directory must be removed after cancelled async fetch"
    );

    // Repository lock must be released so follow-up operations succeed immediately.
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void { assert(Repository.open("/repo").status().clean); }
        "#,
        test_data(vfs),
    )
    .await;
}

#[tokio::test]
async fn shallow_clone_of_empty_bare_remote_fails_cleanly() {
    let upstream = bare_upstream();
    let http = Arc::new(PushServer::new(
        upstream.path().to_owned(),
        PushAuthMode::None,
    ));
    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = http;
    run_source(
        r#"
        import { Repository } from "submilli:git";
        function main(): void {
            let caught = "";
            try {
                Repository.clone("https://example.com/repo.git", "/empty");
            } catch (e) {
                caught = (e as Error).message;
            }
            assert(
                caught.includes("remote HEAD does not identify a branch"),
                caught
            );
        }
    "#,
        data,
    )
    .await;
    assert!(!vfs.root().join("empty/.git").exists());
}

#[test]
fn default_fetch_arguments_preserve_legacy_serialization_shape() {
    let default_args = serde_json::to_value(FetchArguments {
        remote: "origin".into(),
        branch: "main".into(),
        depth: FetchDepth::Default,
    })
    .unwrap();
    assert_eq!(default_args, json!({"remote": "origin", "branch": "main"}));

    let shallow_args = serde_json::to_value(FetchArguments {
        remote: "origin".into(),
        branch: "main".into(),
        depth: FetchDepth::Shallow(DEFAULT_SHALLOW_DEPTH),
    })
    .unwrap();
    assert_eq!(
        shallow_args,
        json!({"remote": "origin", "branch": "main", "depth": {"Shallow": 50}})
    );

    let full_args = serde_json::to_value(FetchArguments {
        remote: "origin".into(),
        branch: "main".into(),
        depth: FetchDepth::Full,
    })
    .unwrap();
    assert_eq!(
        full_args,
        json!({"remote": "origin", "branch": "main", "depth": "Full"})
    );
}

#[test]
fn shallow_commits_rejects_blank_lines_and_directory_shallow_file() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    native(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join(".git/shallow"), "\n").unwrap();
    let snapshot = storage::Snapshot::open_unmetered(
        &location::Location::at(repo),
        Arc::new(AtomicBool::new(false)),
        storage::MAX_WORKING_BYTES,
        false,
    )
    .unwrap();
    assert!(snapshot.shallow_commits().is_err());

    std::fs::remove_file(repo.join(".git/shallow")).unwrap();
    std::fs::create_dir(repo.join(".git/shallow")).unwrap();
    assert!(
        snapshot
            .shallow_commits()
            .unwrap_err()
            .to_string()
            .contains("invalid shallow file")
    );
}

#[tokio::test]
async fn git_operations_record_call_log_results_without_effects_or_secrets() {
    use crate::runtime::{BodyCopy, CallOutcome, DecisionLog, DecisionLogConfig, EntryPath};

    struct AllowExceptDeniedPath;
    impl SecurityCheck for AllowExceptDeniedPath {
        fn check(&self, caller: &str, capability: &str, context: &Value) -> CheckOutcome {
            assert_eq!(caller, "main");
            if context.get("path").and_then(Value::as_str) == Some("/denied") {
                return CheckOutcome::Deny {
                    rule: Some(0),
                    reason: format!("denied {capability}"),
                };
            }
            CheckOutcome::Allow { rule: None }
        }
    }

    type WireExchange = (
        String,
        String,
        Vec<u8>,
        crate::stdlib::http::transport::HttpResponse,
        Vec<u8>,
    );
    struct RecordGitHttp {
        inner: PushServer,
        exchanges: Arc<Mutex<Vec<WireExchange>>>,
    }
    struct ReplayGitHttp {
        exchanges: Arc<Mutex<Vec<WireExchange>>>,
        cursor: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl HttpClient for RecordGitHttp {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            panic!("Git must not use a redirect-following transport")
        }

        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body_out: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            let mut captured = Vec::new();
            let response = self
                .inner
                .send_without_redirects_to(request, &mut captured)
                .await?;
            body_out.write_all(&captured).unwrap();
            self.exchanges.lock().unwrap().push((
                request.method.clone(),
                request.url.clone(),
                request.body.clone(),
                response.clone(),
                captured,
            ));
            Ok(response)
        }

        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    #[async_trait::async_trait]
    impl HttpClient for ReplayGitHttp {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            panic!("Git must not use a redirect-following transport")
        }

        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body_out: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            let index = self.cursor.fetch_add(1, Ordering::SeqCst);
            let entries = self.exchanges.lock().unwrap();
            let (method, url, req_body, response, body) = &entries[index];
            assert_eq!(
                (&request.method, &request.url, &request.body),
                (method, url, req_body)
            );
            body_out.write_all(body).unwrap();
            Ok(response.clone())
        }

        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    let script = r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";

        function main(): void {
            const initOpts = { branch: "main", extraSecret: "undeclared-opt-secret" };
            const seed = Repository.init("/seed", initOpts);
            seed.addRemote("origin", "https://example.com/temp.git");
            seed.setRemoteUrl("origin", "https://example.com/repo.git");
            fs.writeText("/seed/notes.txt", "x".repeat(16384));
            fs.write("/seed/bin.dat", new Uint8Array([0xff, 0x00, 0xfe]));
            seed.add(["notes.txt", "bin.dat"]);
            const firstId = seed.commit("seed commit");
            assert(firstId.length === 40);
            seed.createBranch("topic");
            seed.switchBranch("topic");
            seed.switchBranch("main");
            const firstPush = seed.push("origin", "main");
            assert(!firstPush.upToDate);

            const cloneOpts = { branch: "main", depth: 5, extraSecret: "undeclared-opt-secret" };
            const cloned = Repository.clone("https://example.com/repo.git", "/clone", cloneOpts);
            assert(cloned.status().clean);

            fs.writeText("/seed/notes.txt", "y".repeat(16384));
            seed.add(["notes.txt"]);
            seed.commit("second commit");
            seed.push("origin", "main");

            const repo = Repository.open("/clone");
            const fetched = repo.fetch("origin", "main", { depth: 5 });
            assert(fetched.branches.length === 1);
            const pulled = repo.pull("origin", "main", { shallow: false });
            assert(pulled.previous !== pulled.current);
            assert(repo.status().clean);
            const logOpts = { limit: 2, extraSecret: "undeclared-opt-secret" };
            assert(repo.log(logOpts).commits.length === 2);
            fs.writeText("/clone/local.txt", "working\n");
            const diffOpts = { mode: "working", extraSecret: "undeclared-opt-secret" };
            assert(repo.diff(diffOpts).patch.length === 0);
            fs.remove("/clone/local.txt");
            assert(repo.ls("HEAD").length === 2);
            assert(repo.show("HEAD", "notes.txt").length === 16384);
            assert(repo.show("HEAD", "bin.dat").length === 3);
            assert(repo.branches().length >= 1);
            assert(repo.remotes()[0].url === "https://example.com/repo.git");

            for (const attempt of [
                () => { Repository.clone("https://user:url-secret@example.com/repo.git?token=query-secret", "/bad"); },
                () => { Repository.clone("oauth2:glpat-url-secret@gitlab.com/org/repo.git", "/bad"); },
                () => { repo.addRemote("bad", "https://user:url-secret@example.com/repo.git?token=query-secret"); },
                () => { repo.addRemote("bad", "user:url-secret@github.com:org/repo.git"); },
                () => { repo.setRemoteUrl("origin", "https://user:url-secret@example.com/repo.git?token=query-secret"); },
                () => { Repository.open("/denied"); },
            ]) {
                let caught = false;
                try { attempt(); } catch (e: Error) { caught = true; }
                assert(caught);
            }
        }
    "#;

    let run_workflow = |config: Option<DecisionLogConfig>| async move {
        let upstream = bare_upstream();
        let http = Arc::new(PushServer::new(
            upstream.path().to_owned(),
            PushAuthMode::Always,
        ));
        let tokens = Arc::new(Token(std::sync::atomic::AtomicU64::new(0)));
        let vfs = Vfs::tempdir().unwrap();
        let mut data = test_data(vfs);
        assert!(data.effects.is_none());
        data.http_client = http;
        data.secret_provider = tokens.clone();
        data.security_check = Arc::new(AllowExceptDeniedPath);
        let log = config.map(|cfg| DecisionLog::install(&mut data, cfg));
        let fuel = host_fuel_of(script, data).await;
        assert!(tokens.0.load(Ordering::Relaxed) > 0);
        (fuel, log.map(|log| log.finish()))
    };

    let (_, log) = run_workflow(Some(DecisionLogConfig::default())).await;
    let (_, capped_log) = run_workflow(Some(DecisionLogConfig {
        max_payload_bytes: 32,
        ..DecisionLogConfig::default()
    }))
    .await;

    // `git upload-pack` sideband progress and multi-threaded pack compression vary wire
    // byte counts across subprocess spawns under CI load; record the first run's wire
    // exchanges and replay those exact bytes so fuel parity isolates `DecisionLog`.
    let parity_upstream = tempfile::tempdir().unwrap();
    native(parity_upstream.path(), &["init", "-b", "main"]);
    native(parity_upstream.path(), &["config", "user.name", "Upstream"]);
    native(
        parity_upstream.path(),
        &["config", "user.email", "upstream@example.com"],
    );
    std::fs::write(parity_upstream.path().join("notes.txt"), "deterministic\n").unwrap();
    native(parity_upstream.path(), &["add", "."]);
    native(parity_upstream.path(), &["commit", "-m", "fixed"]);
    let parity_script = r#"
        import { Repository } from "submilli:git";
        function main(): void {
            const repo = Repository.clone("https://example.com/repo.git", "/repo");
            repo.fetch("origin", "main");
            assert(repo.status().clean);
            assert(repo.log().commits.length === 1);
            assert(repo.diff().patch.length === 0);
            assert(repo.ls("HEAD").length === 1);
            assert(repo.show("HEAD", "notes.txt").length === 14);
            assert(repo.branches().length === 1);
            assert(repo.remotes().length === 1);
        }
    "#;
    let exchanges = Arc::new(Mutex::new(Vec::new()));
    let mut unrecorded_data = test_data(Vfs::tempdir().unwrap());
    unrecorded_data.http_client = Arc::new(RecordGitHttp {
        inner: PushServer::new(parity_upstream.path().to_owned(), PushAuthMode::None),
        exchanges: Arc::clone(&exchanges),
    });
    unrecorded_data.security_check = Arc::new(AllowExceptDeniedPath);
    let unrecorded_fuel = host_fuel_of(parity_script, unrecorded_data).await;

    let replay_http = Arc::new(ReplayGitHttp {
        exchanges: Arc::clone(&exchanges),
        cursor: std::sync::atomic::AtomicUsize::new(0),
    });
    let mut recorded_data = test_data(Vfs::tempdir().unwrap());
    recorded_data.http_client = replay_http.clone();
    recorded_data.security_check = Arc::new(AllowExceptDeniedPath);
    let _ = DecisionLog::install(&mut recorded_data, DecisionLogConfig::default());
    let recorded_fuel = host_fuel_of(parity_script, recorded_data).await;
    assert_eq!(
        replay_http.cursor.load(Ordering::SeqCst),
        exchanges.lock().unwrap().len()
    );
    assert_eq!(recorded_fuel, unrecorded_fuel);

    let log = log.expect("recorded output");
    let capped_log = capped_log.expect("capped output");

    let serialized_calls = serde_json::to_string(&log.calls).unwrap();
    let serialized_decisions = serde_json::to_string(&log.records).unwrap();
    for secret in [
        "host-only-token",
        "url-secret",
        "glpat-url-secret",
        "query-secret",
        "undeclared-opt-secret",
    ] {
        assert!(
            !serialized_calls.contains(secret),
            "{secret} leaked in calls"
        );
        assert!(
            !serialized_decisions.contains(secret),
            "{secret} leaked in decisions"
        );
    }
    assert!(
        serialized_calls.contains("https://[masked]@example.com/repo.git?token=[masked]"),
        "{serialized_calls}"
    );

    let git_calls: Vec<_> = log
        .calls
        .iter()
        .filter(|call| call.capability.starts_with("git."))
        .collect();
    assert!(
        !git_calls
            .iter()
            .any(|call| matches!(call.capability.as_str(), "git.read" | "git.write")),
        "worker policy gates must attach to their high-level git.<op> call: {git_calls:#?}"
    );

    for expected in [
        "git.init",
        "git.addRemote",
        "git.setRemoteUrl",
        "git.add",
        "git.commit",
        "git.createBranch",
        "git.switchBranch",
        "git.push",
        "git.clone",
        "git.open",
        "git.fetch",
        "git.pull",
        "git.status",
        "git.log",
        "git.diff",
        "git.ls",
        "git.show",
        "git.branches",
        "git.remotes",
    ] {
        assert!(
            git_calls
                .iter()
                .any(|call| call.capability == expected
                    && call.outcome == Some(CallOutcome::Returned)),
            "missing completed {expected}: {git_calls:#?}"
        );
    }

    // Clone, fetch, and pull record only their small guest summary JSON, never packfile bytes.
    for summary_op in ["git.clone", "git.fetch", "git.pull"] {
        let call = git_calls
            .iter()
            .find(|call| {
                call.capability == summary_op && call.outcome == Some(CallOutcome::Returned)
            })
            .unwrap();
        let response = call.response.as_ref().expect("summary response");
        assert!(
            response.bytes > 0 && response.bytes < 256,
            "{summary_op} recorded {} bytes: {response:?}",
            response.bytes
        );
    }

    let shows: Vec<_> = git_calls
        .iter()
        .filter(|call| call.capability == "git.show")
        .collect();
    assert_eq!(shows.len(), 2);
    let text_show = shows[0].response.as_ref().unwrap();
    assert_eq!(text_show.bytes, 16_384);
    assert!(matches!(&text_show.body, Some(BodyCopy::Text(text)) if text.len() == 16_384));
    let binary_show = shows[1].response.as_ref().unwrap();
    assert_eq!(binary_show.bytes, 3);
    assert!(matches!(&binary_show.body, Some(BodyCopy::Base64(_))));

    let capped_show = capped_log
        .calls
        .iter()
        .find(|call| call.capability == "git.show")
        .unwrap()
        .response
        .as_ref()
        .unwrap();
    assert!(capped_show.truncated);
    assert_eq!(capped_show.bytes, 16_384);
    assert!(matches!(&capped_show.body, Some(BodyCopy::Text(text)) if text.len() == 32));

    let commits: Vec<_> = git_calls
        .iter()
        .filter(|call| call.capability == "git.commit")
        .collect();
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[0].response.as_ref().unwrap().bytes, 40);

    // Every Git decision carries EntryPath::Git, increments seq from 1 per capability,
    // and points at its owning high-level CallRecord.
    let git_decisions: Vec<_> = log
        .records
        .iter()
        .filter(|record| record.capability.starts_with("git."))
        .collect();
    assert!(git_decisions.iter().all(|r| r.entry_path == EntryPath::Git));
    let read_seqs: Vec<u64> = git_decisions
        .iter()
        .filter(|r| r.capability == "git.read")
        .map(|r| r.seq)
        .collect();
    assert_eq!(read_seqs, (1..=read_seqs.len() as u64).collect::<Vec<_>>());
    for decision in &git_decisions {
        assert!(
            git_calls
                .iter()
                .any(|call| call.call_index == decision.call_index),
            "decision not linked to a git call: {decision:#?}"
        );
    }
    let denied_open = git_calls
        .iter()
        .rfind(|call| call.capability == "git.open")
        .unwrap();
    assert_eq!(denied_open.outcome, Some(CallOutcome::Failed));
    assert!(denied_open.response.is_none());

    let fetch_call = git_calls
        .iter()
        .find(|call| call.capability == "git.fetch")
        .unwrap();
    assert_eq!(
        fetch_call.request.as_ref().unwrap().meta,
        serde_json::json!({ "path": "/clone", "remote": "origin", "branch": "main", "depth": 5 })
    );
    let pull_call = git_calls
        .iter()
        .find(|call| call.capability == "git.pull")
        .unwrap();
    assert_eq!(
        pull_call.request.as_ref().unwrap().meta,
        serde_json::json!({ "path": "/clone", "remote": "origin", "branch": "main", "shallow": false })
    );
}

#[tokio::test]
async fn git_call_log_preserves_package_attribution_and_lines_past_decision_cap() {
    use crate::runtime::call_log::CallOutcome;
    use crate::runtime::decision::{DecisionLog, DecisionLogConfig};

    let package = crate::compile_package(
        "@submilli/git-helper",
        crate::ModulePath::from("lib"),
        &[crate::PackageSourceModule {
            path: crate::ModulePath::from("lib"),
            source: r#"
                import { Repository } from "submilli:git";
                export function createAndCheck(path: string): boolean {
                    const repo = Repository.init(path);
                    return repo.status().clean;
                }
            "#,
        }],
        &[],
    )
    .unwrap();

    let vfs = Vfs::tempdir().unwrap();
    let mut data = test_data(vfs);
    // Only the first decision fits, while every CallRecord still fits `max_calls`.
    let log = DecisionLog::install(
        &mut data,
        DecisionLogConfig {
            max_decisions: 1,
            max_calls: 10,
            ..DecisionLogConfig::default()
        },
    );
    run_with_package(
        r#"
        import { createAndCheck } from "@submilli/git-helper";
        function main(): void {
            assert(createAndCheck("/pkg-repo"));
        }
        "#,
        &package,
        data,
    )
    .await;
    let output = log.finish();
    assert_eq!(output.records.len(), 1);
    assert_eq!(output.dropped, 1);
    assert_eq!(output.calls.len(), 2);
    for (call, expected_cap) in output.calls.iter().zip(["git.init", "git.status"]) {
        assert_eq!(call.caller, "@submilli/git-helper");
        assert_eq!(call.capability, expected_cap);
        assert_eq!(call.outcome, Some(CallOutcome::Returned));
        assert!(
            call.line.is_some(),
            "kept {expected_cap} call lost program line: {call:#?}"
        );
        let pkg = call
            .package_line
            .as_ref()
            .expect("kept git call should carry package_line");
        assert_eq!(pkg.package, "@submilli/git-helper");
    }
}

#[tokio::test]
async fn gix_blocking_executor_panic_during_fetch_is_fatal_and_uncatchable() {
    struct PanicOnPostServer {
        inner: GitServer,
        panic_path: &'static str,
    }

    #[async_trait::async_trait]
    impl crate::runtime::HttpClient for PanicOnPostServer {
        async fn send(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }

        async fn send_without_redirects_to(
            &self,
            request: &crate::stdlib::http::transport::HttpRequest,
            body: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::HttpResponse,
            crate::stdlib::http::transport::HttpError,
        > {
            let response = self.inner.send_without_redirects_to(request, body).await;
            if request.method == "POST" {
                executor::inject_worker_panic_for_path(self.panic_path);
            }
            response
        }

        async fn download(
            &self,
            _: &crate::stdlib::http::transport::HttpRequest,
            _: &mut (dyn std::io::Write + Send),
        ) -> std::result::Result<
            crate::stdlib::http::transport::DownloadMeta,
            crate::stdlib::http::transport::HttpError,
        > {
            unreachable!()
        }
    }

    let upstream = tempfile::tempdir().unwrap();
    native(upstream.path(), &["init", "-q", "-b", "main"]);
    native(upstream.path(), &["config", "user.name", "Upstream"]);
    native(
        upstream.path(),
        &["config", "user.email", "upstream@example.com"],
    );
    std::fs::write(upstream.path().join("README.md"), "hello\n").unwrap();
    native(upstream.path(), &["add", "."]);
    native(upstream.path(), &["commit", "-q", "-m", "initial"]);

    let vfs = Vfs::tempdir().unwrap();
    let repo_dir = vfs.root().join("panic-fetch-repo");
    std::fs::create_dir(&repo_dir).unwrap();
    native(&repo_dir, &["init", "-q", "-b", "main"]);
    native(
        &repo_dir,
        &["remote", "add", "origin", "https://example.com/repo.git"],
    );

    let source = r#"
        import { Repository } from "submilli:git";
        import * as fs from "submilli:fs";
        function main(): void {
            try { Repository.open("/panic-fetch-repo").fetch("origin", "main"); }
            catch (e) { fs.writeText("/caught", "must not run"); }
        }
    "#;
    let compiled = crate::compile_script(source, "git.ts", crate::FileId(0), &[], &[]).unwrap();
    let mut data = test_data(vfs.clone());
    data.http_client = Arc::new(PanicOnPostServer {
        inner: GitServer {
            repo: upstream.path().to_owned(),
            authentication: false,
            oversized_response: false,
        },
        panic_path: "/panic-fetch-repo",
    });
    data.install_type_info(compiled.type_info.clone());

    let config = RuntimeConfig::default();
    let engine = config.engine().unwrap();
    let mut store = config.store_async(&engine, data).unwrap();
    crate::runtime::install_tenant_limits(&mut store);
    let module = wasmtime::Module::new(&engine, &compiled.wasm).unwrap();
    let mut linker = Linker::new(&engine);
    install_runtime_async(&mut linker, &mut store)
        .await
        .unwrap();
    let instance = linker.instantiate_async(&mut store, &module).await.unwrap();

    let error = dispatch_main_async(&mut store, &instance)
        .await
        .unwrap_err();
    assert!(
        error.is::<crate::runtime::host::FatalHostError>(),
        "{error:#}"
    );
    assert!(
        error.is::<crate::runtime::blocking::BlockingWorkError>(),
        "{error:#}"
    );
    assert!(!vfs.root().join("caught").exists());
    store.data_mut().blocking_work.finish().await.unwrap();
    assert_eq!(store.data().tenant_limits.host_attached_bytes(), 0);
}

#[tokio::test]
async fn cancelling_during_active_blocking_work_retains_stage_and_lock_until_drain() {
    let vfs = Vfs::tempdir().unwrap();
    let repo_dir = vfs.root().join("repo");
    std::fs::create_dir(&repo_dir).unwrap();
    native(&repo_dir, &["init", "-q", "-b", "main"]);

    let mut workers = crate::runtime::blocking::BlockingWork::default();
    let data = test_data(vfs.clone());
    let budget = Arc::new(WorkingBudget::reserve(&data.tenant_limits, "fetch").unwrap());
    let hold_slot = Arc::new(Mutex::new(None));
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_notify = Arc::new(tokio::sync::Notify::new());
    let executor = gix::BlockingPool::new(Arc::new(executor::GitBlockingExecutor {
        workers: workers.handle(),
        budget: Arc::clone(&budget),
        hold: Arc::clone(&hold_slot),
        cancelled: Arc::clone(&cancelled),
        cancel_notify: Arc::clone(&cancel_notify),
        fatal_error: Arc::new(Mutex::new(None)),
        path: "/repo".into(),
    }));

    let job = Job {
        op: "fetch".into(),
        path: "/repo".into(),
        caller: "main".into(),
        config: data.git.clone().unwrap(),
        security: data.security_check.clone(),
        metrics: data.metrics.clone(),
        secrets: data.secret_provider.clone(),
        http: data.http_client.clone(),
        cancelled: Arc::clone(&cancelled),
        cancel_notify: Arc::clone(&cancel_notify),
        executor,
        hold: Arc::clone(&hold_slot),
        max_bytes: storage::MAX_WORKING_BYTES,
        transferred: Arc::new(AtomicU64::new(0)),
        meter: Default::default(),
        algorithm_fuel: Arc::new(work::AlgorithmWork::new(u64::MAX)),
        denial: Arc::new(Mutex::new(None)),
        history_cache: None,
        call_ticket: None,
    };

    let snapshot = worker::open_repository_for_write(&vfs, &job).await.unwrap();
    let stage_exists = || {
        std::fs::read_dir(&repo_dir).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".git-submilli-")
        })
    };
    assert!(stage_exists(), "stage directory should exist while open");

    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, gate) = std::sync::mpsc::channel();
    {
        let sync_repo = snapshot.sync_repo();
        let blocking_fut = sync_repo.run_blocking(move |_repo| {
            started.send(()).unwrap();
            gate.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        });
        tokio::pin!(blocking_fut);
        tokio::select! {
            res = &mut blocking_fut => panic!("blocking task ended early: {res:?}"),
            res = ready => res.unwrap(),
        }
        // Cancel caller: drop `blocking_fut` and `sync_repo` at end of block.
    }
    drop(snapshot);
    drop(job);
    drop(hold_slot);
    drop(budget);

    // Stage directory AND repository lock must STILL be held while the abandoned worker runs!
    assert!(
        stage_exists(),
        "stage directory must remain intact until abandoned blocking worker exits"
    );
    let location = location::Location::at(&repo_dir);
    let lock_attempt = tokio::time::timeout(
        std::time::Duration::from_millis(30),
        lock::RepositoryLock::acquire(
            location.identity,
            &AtomicBool::new(false),
            &tokio::sync::Notify::new(),
        ),
    )
    .await;
    assert!(
        lock_attempt.is_err(),
        "RepositoryLock must stay held until abandoned blocking worker exits"
    );

    // Release the worker and drain BlockingWork: stage and lock must then clean up completely.
    release.send(()).unwrap();
    workers.finish().await.unwrap();
    assert!(
        !stage_exists(),
        "stage directory must be removed once abandoned worker is drained"
    );
    assert_eq!(data.tenant_limits.host_attached_bytes(), 0);
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        lock::RepositoryLock::acquire(
            location.identity,
            &AtomicBool::new(false),
            &tokio::sync::Notify::new(),
        ),
    )
    .await
    .expect("RepositoryLock acquisition must not time out after draining abandoned worker")
    .expect("RepositoryLock must be free after draining abandoned worker");
}
