//! REST package-discovery endpoint tests, in-process via `oneshot`.

#[path = "common/in_memory_config.rs"]
mod in_memory_config;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use submilli_server::{AppState, ServerConfig, app};
use tower::ServiceExt;

/// `GET` a discovery route of a blueprint that grants everything, so every
/// stdlib module is visible. `route` is relative to the blueprint.
async fn get(route: &str) -> (StatusCode, Value) {
    get_with("name: open\ndefault: allow\n", route).await
}

/// `GET` a discovery route of `blueprint`, whose name is the YAML's `name`.
async fn get_with(blueprint: &str, route: &str) -> (StatusCode, Value) {
    let blueprint = submilli_blueprint::parse(blueprint).expect("blueprint");
    let name = blueprint.name.clone();
    let state = AppState::new(ServerConfig {
        blueprints: Some(std::sync::Arc::new(
            submilli_server::blueprint::InMemoryBlueprintStore::seed([blueprint])
                .expect("seed blueprints"),
        )),
        ..in_memory_config::config()
    })
    .await
    .expect("AppState");
    let uri = &format!("/v1/blueprints/{name}{route}");
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let resp = app(state).oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn search_lists_all_and_filters_by_symbol() {
    let (status, all) = get("/packages/search").await;
    assert_eq!(status, StatusCode::OK);
    // Every stdlib module but `submilli:llm` and `submilli:embedding`, which need
    // models declared, and `submilli:secrets` and `submilli:variables`, whose
    // reads the runtime refuses to programs.
    let listed = all["results"].as_array().unwrap();
    assert_eq!(listed.len(), 10, "got: {all}");
    assert!(
        !listed
            .iter()
            .any(|entry| entry["name"] == "submilli:variables")
    );

    let (_, hit) = get("/packages/search?q=sha256").await;
    let names: Vec<&str> = hit["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["submilli:crypto"]);
}

#[tokio::test]
async fn docs_host_unknown_and_mcp() {
    let (status, doc) = get("/packages/docs?name=submilli:http").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(doc["source"], "host");
    assert!(
        !doc["declarations"]
            .as_str()
            .unwrap()
            .contains("@capability")
    );
    assert!(
        doc["declarations"]
            .as_str()
            .unwrap_or("")
            .contains("function get("),
        "got: {doc}"
    );

    let (status, code) = get("/packages/docs?name=submilli:code").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        code["declarations"]
            .as_str()
            .unwrap()
            .contains("function diffText(")
    );

    let (status, body) = get("/packages/docs?name=nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "unknown_package");

    // `@mcp/<server>` docs are blueprint-scoped; the REST endpoint isn't bound to
    // one, so they resolve through the per-blueprint MCP tool, not here.
    let (status, body) = get("/packages/docs?name=@mcp/linear").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "unknown_mcp_server");
}

#[tokio::test]
async fn docs_omit_capability_tags_but_keep_restriction_notes() {
    for action in ["allow", "ask-human"] {
        let (status, doc) = get_with(
            &format!(
                "name: restricted\npermissions:\n  main:\n    - capability: fs.read\n      filter: 'path == \"/notes.txt\"'\n      action: {action}\n"
            ),
            "/packages/docs?name=submilli:fs",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{doc}");
        let declarations = doc["declarations"].as_str().unwrap();
        assert!(declarations.contains("function readText("), "{doc}");
        assert!(!declarations.contains("function writeText("), "{doc}");
        assert!(declarations.contains("/notes.txt"), "{doc}");
        assert!(!declarations.contains("@capability"), "{doc}");
    }
}

#[tokio::test]
async fn docs_redirects_a_builtin_name_rather_than_erroring() {
    // Returned `404 unknown_package` before the cross-namespace redirect.
    let (status, doc) = get("/packages/docs?name=Temporal").await;
    assert_eq!(status, StatusCode::OK, "got: {doc}");
    assert_eq!(doc["source"], "builtin");
    assert!(
        doc["declarations"]
            .as_str()
            .unwrap_or("")
            .starts_with("namespace Temporal {"),
        "got: {doc}"
    );
    // A `source` tag is a machine field; the prose has to say it too, or a
    // model reading the description writes an `import` for a global.
    let description = doc["description"].as_str().unwrap_or("");
    assert!(description.contains("import"), "got: {description}");
    assert!(description.contains("built-in"), "got: {description}");
}

#[tokio::test]
async fn docs_redirect_resolves_a_dotted_builtin_path() {
    // The composed case: the redirect has to run the path-aware lookup, not an
    // exact-name one, or the dot makes it miss.
    let (status, slice) = get("/packages/docs?name=Temporal.Instant").await;
    assert_eq!(status, StatusCode::OK, "got: {slice}");
    assert_eq!(slice["source"], "builtin");
    let declarations = slice["declarations"].as_str().unwrap_or("");
    assert!(
        declarations.contains("interface InstantConstructor {"),
        "got: {declarations}"
    );
    assert!(
        !declarations.contains("interface ZonedDateTime {"),
        "got: {declarations}"
    );

    let (_, full) = get("/packages/docs?name=Temporal").await;
    assert!(
        declarations.len() * 4 < full["declarations"].as_str().unwrap_or("").len(),
        "the slice is meant to be much smaller than the namespace"
    );
}

#[tokio::test]
async fn docs_miss_in_both_catalogs_suggests_the_closest_name() {
    let (status, body) = get("/packages/docs?name=Temporel").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["did_you_mean"], "Temporal", "got: {body}");

    // A typo still suggests; it is not served, because the guess could be wrong.
    let (status, body) = get("/packages/docs?name=htp").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["did_you_mean"], "submilli:http", "got: {body}");
}

#[tokio::test]
async fn docs_serves_a_bare_stdlib_name_and_says_it_was_wrong() {
    // `fs` is two characters, below the edit-distance guard, and the name an
    // agent writes when it means `submilli:fs`.
    let (status, body) = get("/packages/docs?name=fs").await;
    assert_eq!(status, StatusCode::OK, "got: {body}");
    assert_eq!(body["name"], "submilli:fs", "got: {body}");
    assert_eq!(body["requested_name"], "fs", "got: {body}");
    assert_eq!(body["source"], "host");
    assert!(body["error"].is_null(), "got: {body}");
    let correction = body["correction"].as_str().unwrap_or("");
    assert!(
        correction.contains("submilli:fs") && correction.contains("Do not import `fs`"),
        "got: {correction}"
    );
    assert!(
        correction.contains("does not exist"),
        "the asked name must be called wrong, got: {correction}"
    );
    let description = body["description"].as_str().unwrap_or("");
    assert!(
        description.starts_with("Wrong package name:"),
        "the prose a model reads has to lead with the mistake, got: {description}"
    );
    assert!(
        body["declarations"]
            .as_str()
            .unwrap_or("")
            .contains("function "),
        "got: {body}"
    );

    let (status, body) = get("/packages/docs?name=http").await;
    assert_eq!(status, StatusCode::OK, "got: {body}");
    assert_eq!(body["name"], "submilli:http", "got: {body}");
    assert_eq!(body["requested_name"], "http");
    assert!(
        body["correction"]
            .as_str()
            .unwrap_or("")
            .contains("Do not import `http`"),
        "got: {body}"
    );
}

#[tokio::test]
async fn docs_does_not_reveal_a_hidden_module_by_its_bare_name() {
    let (status, body) = get_with("name: closed\ndefault: deny\n", "/packages/docs?name=fs").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "got: {body}");
    assert_eq!(body["error"], "unknown_package", "got: {body}");
    assert!(
        !body.to_string().contains("submilli:fs"),
        "a hidden module must not be named, not even as a suggestion, got: {body}"
    );
}

#[tokio::test]
async fn docs_unknown_member_lists_the_members_that_exist() {
    let (status, body) = get("/packages/docs?name=Temporal.Foo").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let message = body["message"].as_str().unwrap_or("");
    assert!(message.contains("Instant"), "got: {message}");
    assert!(message.contains("Now"), "got: {message}");
}

#[tokio::test]
async fn zero_hit_search_lists_what_is_available() {
    let (status, body) = get("/packages/search?q=nothingmatchesthis").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["results"].as_array().unwrap().is_empty(),
        "got: {body}"
    );

    let listed = body["available_packages"].as_array().expect("a catalog");
    assert!(!listed.is_empty(), "got: {body}");
    assert!(
        listed.iter().any(|e| e["name"] == "submilli:crypto"),
        "got: {body}"
    );
    // Summary-only: a pointer, not a payload.
    for entry in listed {
        assert!(entry["declarations"].is_null(), "got: {entry}");
        assert!(entry["name"].is_string() && entry["source"].is_string());
        assert!(entry["description"].as_str().unwrap_or("").len() > 1);
    }
    // Built-ins are named, not folded into results — folding them in would
    // teach a model to write an `import` for a global.
    // Over REST the pointer names the endpoint, not the MCP tool a REST caller
    // has no way to invoke.
    let pointer = body["builtins"].as_str().unwrap_or("");
    assert!(
        pointer.contains("/v1/blueprints/open/builtins/docs"),
        "got: {pointer}"
    );
    assert!(
        !listed.iter().any(|e| e["name"] == "Temporal"),
        "got: {body}"
    );
}

#[tokio::test]
async fn a_search_that_hits_is_unchanged() {
    let (_, body) = get("/packages/search?q=sha256").await;
    assert_eq!(body["results"].as_array().unwrap().len(), 1, "got: {body}");
    assert!(body["available_packages"].is_null(), "got: {body}");
    assert!(body["builtins"].is_null(), "got: {body}");
}

#[tokio::test]
async fn builtins_catalog_and_docs() {
    let (status, cat) = get("/builtins").await;
    assert_eq!(status, StatusCode::OK);
    let types: Vec<&str> = cat["types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    assert!(
        types.contains(&"Array") && types.contains(&"Map"),
        "got: {cat}"
    );
    assert!(
        cat["namespaces"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n == "Temporal"),
        "got: {cat}"
    );

    let (status, docs) = get("/builtins/docs?name=Array").await;
    assert_eq!(status, StatusCode::OK);
    let doc = &docs["results"][0];
    assert_eq!(doc["name"], "Array");
    assert!(
        doc["declarations"]
            .as_str()
            .unwrap_or("")
            .contains("interface Array<"),
        "got: {doc}"
    );

    // An unknown name is reported in its entry rather than failing the batch.
    let (status, body) = get("/builtins/docs?name=Promise").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["error"], "unknown_builtin");
}

#[tokio::test]
async fn builtin_docs_names_the_packages_docs_call_for_a_package_name() {
    let (status, body) = get("/builtins/docs?name=submilli:http").await;
    assert_eq!(status, StatusCode::OK);
    let body = &body["results"][0];
    assert_eq!(body["error"], "not_a_builtin", "got: {body}");
    // The correcting call names the REST route, since this is the REST surface.
    let message = body["message"].as_str().unwrap_or("");
    assert!(
        message.contains("/v1/blueprints/open/packages/docs?name=submilli:http"),
        "got: {message}"
    );
    assert!(body["declarations"].is_null(), "got: {body}");
}

#[tokio::test]
async fn builtin_docs_resolves_a_dotted_path_and_reports_a_bad_member() {
    let (status, body) = get("/builtins/docs?name=Temporal.Instant&name=Temporal.Foo").await;
    assert_eq!(status, StatusCode::OK, "got: {body}");
    assert!(
        body["results"][0]["declarations"]
            .as_str()
            .unwrap_or("")
            .contains("interface InstantConstructor {"),
        "got: {body}"
    );

    assert!(
        body["results"][1]["message"]
            .as_str()
            .unwrap_or("")
            .contains("Instant"),
        "got: {body}"
    );
}

mod blueprint_scoped {
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::Arc;

    use axum::Router;
    use interpreter::{ModulePath, PackageSourceModule, compile_package};
    use submilli_blueprint::Blueprint;
    use submilli_build::{
        ArtifactMetadata, ArtifactSource, write_package_artifact_with_docs_and_sources,
    };
    use submilli_server::blueprint::InMemoryBlueprintStore;

    use super::*;

    const BLUEPRINT: &str = "scoped";

    fn write_package(store_root: &Path) {
        write_package_documented(store_root, "Pied Piper tooling for tests.");
    }

    fn write_package_documented(store_root: &Path, documentation: &str) {
        const SOURCE: &str = "export function ping(): number { return 1; }";
        let package = compile_package(
            "@pied-piper/tools",
            ModulePath::from("lib"),
            &[PackageSourceModule {
                path: ModulePath::from("lib"),
                source: SOURCE,
            }],
            &[],
        )
        .expect("compile synthetic package");
        write_package_artifact_with_docs_and_sources(
            store_root.join("@pied-piper").join("tools"),
            &package.wasm,
            &package.type_info,
            &submilli_build::derive_capability_schema(
                &package.declaration,
                &[],
                &package.required_capabilities,
            ),
            &package.declaration,
            &ArtifactMetadata::new("@pied-piper/tools", "0.0.0-test", Vec::new()),
            documentation,
            &[ArtifactSource {
                path: ModulePath::from("lib"),
                text: SOURCE.to_string(),
            }],
        )
        .expect("write synthetic package artifact");
    }

    fn router(store_root: &Path) -> Router {
        router_declaring(store_root, ["@pied-piper/tools".to_string()])
    }

    /// A router whose blueprint declares `packages`, of which only
    /// `@pied-piper/tools` has an artifact on disk.
    fn router_declaring(store_root: &Path, packages: impl IntoIterator<Item = String>) -> Router {
        write_package(store_root);
        let blueprints = Arc::new(
            InMemoryBlueprintStore::seed([Blueprint {
                name: BLUEPRINT.into(),
                packages: packages.into_iter().collect::<BTreeSet<String>>(),
                ..Default::default()
            }])
            .expect("seed blueprints"),
        );
        let config = ServerConfig {
            blueprints: Some(blueprints),
            package_store_root: Some(store_root.to_path_buf()),
            ..in_memory_config::config()
        };
        app(futures::executor::block_on(AppState::new(config)).expect("build AppState"))
    }

    async fn get_from(router: Router, uri: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn get_text_from(router: Router, uri: &str) -> (StatusCode, String, String) {
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let status = resp.status();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            String::from_utf8_lossy(&bytes).to_string(),
            content_type,
        )
    }

    fn names(body: &Value) -> Vec<String> {
        body["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn routes_nested_under_a_blueprint_answer_for_that_blueprint() {
        let store = tempfile::tempdir().unwrap();

        let (status, body) = get_from(
            router(store.path()),
            "/v1/blueprints/scoped/packages/search?q=ping",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(names(&body), ["@pied-piper/tools"], "got: {body}");

        let (status, markdown, content_type) = get_text_from(
            router(store.path()),
            "/v1/blueprints/scoped/packages/docs?name=@pied-piper/tools",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(content_type.starts_with("text/markdown"), "{content_type}");
        assert!(markdown.contains("ping"), "got: {markdown}");

        let (status, body) = get_from(router(store.path()), "/v1/blueprints/scoped/builtins").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["types"].as_array().unwrap().iter().any(|t| t == "Map"));
    }

    #[tokio::test]
    async fn nested_builtin_docs_answers_every_name_and_corrects_in_its_own_terms() {
        let store = tempfile::tempdir().unwrap();
        let (status, body) = get_from(
            router(store.path()),
            "/v1/blueprints/scoped/builtins/docs?name=Array&name=Temporal.Instant&name=submilli:crypto",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "got: {body}");
        let results = body["results"].as_array().unwrap();
        assert_eq!(results.len(), 3, "got: {body}");
        assert!(results[0]["declarations"].is_string(), "got: {body}");
        assert!(results[1]["declarations"].is_string(), "got: {body}");
        assert_eq!(results[2]["error"], "not_a_builtin", "got: {body}");
        let message = results[2]["message"].as_str().unwrap_or("");
        assert!(
            message.contains("/v1/blueprints/scoped/packages/docs?name=submilli:crypto"),
            "got: {message}"
        );
    }

    #[tokio::test]
    async fn nested_routes_refuse_a_blueprint_that_is_not_registered() {
        let store = tempfile::tempdir().unwrap();
        for route in [
            "packages/search",
            "packages/docs?name=submilli:json",
            "builtins",
            "builtins/docs?name=Array",
        ] {
            let (status, body) = get_from(
                router(store.path()),
                &format!("/v1/blueprints/ghost/{route}"),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{route}");
            assert_eq!(body["error"], "not_found", "{route}: {body}");
        }
    }

    #[tokio::test]
    async fn llm_rest_discovery_requires_models_and_permission() {
        let config = "llm:\n  providers:\n    test:\n      type: anthropic\n  models:\n    test-model:\n      provider: test\n";
        for (configuration, default, visible) in [
            ("", "allow", false),
            (config, "deny", false),
            (config, "allow", true),
            // A deprecated spelling of `deny`.
            (config, "ask-human", false),
        ] {
            let blueprint = submilli_blueprint::parse(&format!(
                "name: scoped\ndefault: {default}\n{configuration}"
            ))
            .unwrap();
            let router = app(AppState::new(ServerConfig {
                blueprints: Some(Arc::new(
                    InMemoryBlueprintStore::seed([blueprint]).expect("seed blueprints"),
                )),
                ..in_memory_config::config()
            })
            .await
            .unwrap());
            for query in ["", "models", "submilli:llm", "nothingmatchesthis"] {
                let (status, body) = get_from(
                    router.clone(),
                    &format!("/v1/blueprints/scoped/packages/search?q={query}"),
                )
                .await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(body.to_string().contains("submilli:llm"), visible, "{body}");
            }
            let (status, body) = get_from(
                router.clone(),
                "/v1/blueprints/scoped/packages/docs?name=submilli:llm",
            )
            .await;
            assert_eq!(
                status,
                if visible {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                }
            );
            assert_eq!(body["source"] == "host", visible);
            let (_, body) = get_from(
                router.clone(),
                "/v1/blueprints/scoped/packages/docs?name=submilli:llmx",
            )
            .await;
            assert_eq!(body["did_you_mean"] == "submilli:llm", visible, "{body}");
            let (status, body) = get_from(router.clone(), "/v1/blueprints/scoped/prompt").await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                body["prompt"].as_str().unwrap().contains("Model calls"),
                visible
            );
        }
    }

    #[tokio::test]
    async fn embedding_rest_discovery_requires_aliases_and_permission() {
        let config = "embedding:\n  providers:\n    test:\n      type: huggingface\n      base_url: https://hf.example.com\n  models:\n    docs:\n      provider: test\n      model: bge\n      dimensions: 4\n";
        for (configuration, default, visible) in [
            ("", "allow", false),
            (config, "deny", false),
            (config, "allow", true),
            // A deprecated spelling of `deny`.
            (config, "ask-human", false),
        ] {
            let blueprint = submilli_blueprint::parse(&format!(
                "name: scoped\ndefault: {default}\n{configuration}"
            ))
            .unwrap();
            let router = app(AppState::new(ServerConfig {
                volume_root: Some(tempfile::tempdir().unwrap().keep()),
                blueprints: Some(Arc::new(
                    InMemoryBlueprintStore::seed([blueprint]).expect("seed blueprints"),
                )),
                ..ServerConfig::default()
            })
            .await
            .unwrap());
            for query in ["", "embed", "submilli:embedding", "nothingmatchesthis"] {
                let (status, body) = get_from(
                    router.clone(),
                    &format!("/v1/blueprints/scoped/packages/search?q={query}"),
                )
                .await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(
                    body.to_string().contains("submilli:embedding"),
                    visible,
                    "{body}"
                );
            }
            let (status, body) = get_from(
                router.clone(),
                "/v1/blueprints/scoped/packages/docs?name=submilli:embedding",
            )
            .await;
            assert_eq!(
                status,
                if visible {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                }
            );
            assert_eq!(body["source"] == "host", visible);
            let (_, body) = get_from(
                router.clone(),
                "/v1/blueprints/scoped/packages/docs?name=submilli:embeddingx",
            )
            .await;
            assert_eq!(
                body["did_you_mean"] == "submilli:embedding",
                visible,
                "{body}"
            );
            let (status, body) = get_from(router.clone(), "/v1/blueprints/scoped/prompt").await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                body["prompt"]
                    .as_str()
                    .unwrap()
                    .contains("Embeddings (`submilli:embedding`)"),
                visible
            );
        }
    }

    #[tokio::test]
    async fn policy_hides_libraries_from_rest_discovery() {
        let store = tempfile::tempdir().unwrap();
        let router = router(store.path());
        for name in [
            "submilli:http",
            "submilli:fs",
            "submilli:code",
            "submilli:session",
        ] {
            for query in ["", name, "nothingmatchesthis"] {
                let (status, body) = get_from(
                    router.clone(),
                    &format!("/v1/blueprints/scoped/packages/search?q={query}"),
                )
                .await;
                assert_eq!(status, StatusCode::OK);
                assert!(!body.to_string().contains(name), "{body}");
            }
            let (status, body) = get_from(
                router.clone(),
                &format!("/v1/blueprints/scoped/packages/docs?name={name}"),
            )
            .await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(body["error"], "unknown_package");
        }
    }

    #[tokio::test]
    async fn search_includes_the_blueprint_packages() {
        let store = tempfile::tempdir().expect("tempdir");
        let (status, scoped) = get_from(
            router(store.path()),
            "/v1/blueprints/scoped/packages/search",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            names(&scoped).contains(&"@pied-piper/tools".to_string()),
            "search must list the blueprint's packages, got: {scoped}"
        );
    }

    #[tokio::test]
    async fn a_zero_hit_scoped_search_lists_every_source_it_can_see() {
        let store = tempfile::tempdir().expect("tempdir");
        let (status, body) = get_from(
            router(store.path()),
            "/v1/blueprints/scoped/packages/search?q=nothingmatchesthis",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body["results"].as_array().unwrap().is_empty(),
            "got: {body}"
        );

        let listed = body["available_packages"].as_array().expect("a catalog");
        // The listing covers every source the call site can see, not just
        // the stdlib half `search_json_with_catalog` would have reached.
        assert!(
            listed.iter().any(|e| e["name"] == "submilli:crypto"),
            "got: {body}"
        );
        let registry = listed
            .iter()
            .find(|e| e["name"] == "@pied-piper/tools")
            .unwrap_or_else(|| panic!("registry package missing from listing: {body}"));
        assert_eq!(registry["source"], "registry", "got: {registry}");
        assert!(body["builtins"].is_string(), "got: {body}");
    }

    #[tokio::test]
    async fn a_registry_only_hit_is_a_hit_not_a_miss() {
        let store = tempfile::tempdir().expect("tempdir");
        // Nothing in the stdlib matches `ping`, so the stdlib-and-mcp result set
        // is empty at the point `search_json_results` returns. The catalog must
        // not appear beside this hit — the case that fails if the miss branch is
        // placed inside `search_json_results` rather than after the extension.
        let (status, body) = get_from(
            router(store.path()),
            "/v1/blueprints/scoped/packages/search?q=ping",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            names(&body),
            vec!["@pied-piper/tools".to_string()],
            "got: {body}"
        );
        assert!(body["available_packages"].is_null(), "got: {body}");
        assert!(body["builtins"].is_null(), "got: {body}");
    }

    #[tokio::test]
    async fn docs_resolve_the_blueprint_packages() {
        let store = tempfile::tempdir().expect("tempdir");

        // Registry packages carry a readme, so — exactly like the MCP tool —
        // they come back as markdown text, not JSON with escaped newlines.
        let (status, body, content_type) = get_text_from(
            router(store.path()),
            "/v1/blueprints/scoped/packages/docs?name=@pied-piper/tools",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            content_type.starts_with("text/markdown"),
            "got: {content_type}"
        );
        assert!(
            body.contains("Pied Piper tooling for tests."),
            "got: {body}"
        );
        assert!(body.contains("function ping("), "got: {body}");
    }

    #[tokio::test]
    async fn malformed_installed_documentation_is_refused_not_shown_whole() {
        let store = tempfile::tempdir().expect("tempdir");
        let router = router(store.path());
        // Overwrite the artifact after the router wrote the valid one.
        write_package_documented(
            store.path(),
            "Intro.\n\n<!-- submilli:if capability=\"x.test/write\" -->\nHidden.\n",
        );
        let (status, body) = get_from(
            router,
            "/v1/blueprints/scoped/packages/docs?name=@pied-piper/tools",
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "got: {body}");
        assert_eq!(body["error"], "invalid_documentation", "got: {body}");
        let message = body["message"].as_str().unwrap_or("");
        assert!(message.contains("line 3"), "got: {body}");
        assert!(!body.to_string().contains("Hidden."), "got: {body}");
    }

    #[tokio::test]
    async fn docs_suggestions_draw_on_every_catalog_the_call_site_can_see() {
        let store = tempfile::tempdir().expect("tempdir");

        // The blueprint's registry names join the candidate pool, so a near-miss
        // on one is recoverable.
        let (status, body) = get_from(
            router(store.path()),
            "/v1/blueprints/scoped/packages/docs?name=@pied-piper/tool",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["did_you_mean"], "@pied-piper/tools", "got: {body}");
    }

    #[tokio::test]
    async fn a_declared_package_missing_its_artifact_names_the_install() {
        let store = tempfile::tempdir().expect("tempdir");
        let (status, body) = get_from(
            router_declaring(
                store.path(),
                [
                    "@pied-piper/tools".to_string(),
                    "@pied-piper/absent".to_string(),
                ],
            ),
            "/v1/blueprints/scoped/packages/docs?name=@pied-piper/absent",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // A declared-but-unfetched package is not an unknown name, and above all
        // must not be offered as its own did-you-mean.
        assert!(body["did_you_mean"].is_null(), "got: {body}");
        let message = body["message"].as_str().unwrap_or("");
        assert!(message.contains("submilli install"), "got: {body}");
    }

    #[tokio::test]
    async fn docs_redirect_does_not_shadow_a_declared_registry_package() {
        let store = tempfile::tempdir().expect("tempdir");
        // A built-in redirect must not preempt the package sources: exact hits
        // on every namespace stay exactly as they were.
        let (status, body, _) = get_text_from(
            router(store.path()),
            "/v1/blueprints/scoped/packages/docs?name=@pied-piper/tools",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("function ping("), "got: {body}");
    }
}

#[tokio::test]
async fn batch_docs_preserve_order_and_report_missing_names() {
    let blueprint = submilli_blueprint::parse("name: open\ndefault: allow\n").unwrap();
    let state = AppState::new(ServerConfig {
        blueprints: Some(std::sync::Arc::new(
            submilli_server::blueprint::InMemoryBlueprintStore::seed([blueprint]).unwrap(),
        )),
        ..in_memory_config::config()
    })
    .await
    .unwrap();
    let router = app(state);
    for (name, names, expected) in [
        (
            "open",
            serde_json::json!(["fs", "nope", "fs"]),
            StatusCode::OK,
        ),
        ("open", serde_json::json!([]), StatusCode::OK),
        ("missing", serde_json::json!([]), StatusCode::NOT_FOUND),
    ] {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                names
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|name| ("names[]", name.as_str().unwrap())),
            )
            .finish();
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(format!("/v1/blueprints/{name}/packages/docs?{query}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        if expected != StatusCode::OK {
            continue;
        }
        let results = body["results"].as_array().unwrap();
        assert_eq!(results.len(), names.as_array().unwrap().len());
        for (entry, requested) in results.iter().zip(names.as_array().unwrap()) {
            assert_eq!(&entry["name"], requested);
            assert_eq!(entry["found"], requested != "nope");
            assert!(!entry["text"].as_str().unwrap().is_empty());
        }
        if !results.is_empty() {
            assert_eq!(results[0], results[2]);
        }
    }
    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/blueprints/open/packages/docs")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"names":["Map"]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn docs_query_rejects_ambiguous_names_and_preserves_decoded_names() {
    for query in [
        "name=Map&names%5B%5D=Array",
        "name=Map&name=Array",
        "names=Map",
    ] {
        let (status, _) = get(&format!("/packages/docs?{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
    let names = ["submilli:fs", "@scope/a+b & c/δ", "Map", "submilli:fs"];
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(names.iter().map(|name| ("names[]", *name)))
        .finish();
    let (status, body) = get(&format!("/packages/docs?{query}")).await;
    assert_eq!(status, StatusCode::OK);
    let actual: Vec<_> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert_eq!(actual, names);
    assert_eq!(body["results"][1]["found"], false);
}

#[tokio::test]
async fn function_docs_batch_and_default_compatibility() {
    let (_, original) = get("/packages/docs?name=submilli:crypto").await;
    let (_, explicit) = get("/packages/docs?name=submilli:crypto&view=full").await;
    assert_eq!(original, explicit);
    let (status, index) =
        get("/packages/docs?names[]=submilli:crypto&names[]=submilli:http&view=index").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(index["results"].as_array().unwrap().len(), 2);
    let text = index["results"][0]["text"].as_str().unwrap();
    assert!(text.contains("sha256:"), "{text}");
    assert!(!text.contains("function sha256("));
    let requests = serde_json::json!([
        {"name":"submilli:crypto", "functions":["sha256"]},
        {"name":"submilli:http", "functions":["get"]},
        {"name":"submilli:crypto", "functions":["sha25"]}
    ]);
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("requests", &requests.to_string())
        .finish();
    let (status, result) = get(&format!("/packages/functions?{query}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["results"][0]["found"], true, "{result}");
    assert_eq!(result["results"][1]["found"], true, "{result}");
    assert_eq!(result["results"][2]["found"], false);
    assert!(
        result["results"][2]["text"]
            .as_str()
            .unwrap()
            .contains("sha256")
    );
    assert!(
        !result["results"][0]["text"]
            .as_str()
            .unwrap()
            .contains("function sha512")
    );
    let (_, prompt) = get("/prompt").await;
    let (_, enabled) = get("/prompt?function_docs=true").await;
    assert!(prompt["tools"].get("functions").is_none());
    assert!(
        !prompt["prompt"]
            .as_str()
            .unwrap()
            .contains("packages__functions")
    );
    assert!(
        enabled["prompt"]
            .as_str()
            .unwrap()
            .contains("packages__functions")
    );
    for query in ["", "requests=[]", "requests=invalid"] {
        assert_eq!(
            get(&format!("/packages/functions?{query}")).await.0,
            StatusCode::BAD_REQUEST
        );
    }
}
