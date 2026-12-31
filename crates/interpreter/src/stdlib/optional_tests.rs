//! `submilli:agents` and `submilli:skills` end to end: a program compiled and run
//! under a [`Stdlib`] that enables them, against fake providers.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use crate::runtime::agents::{
    AgentCallError, AgentInfo, AgentOutcome, AgentProvider, AgentRequest, AgentUsage,
};
use crate::runtime::skills::{Skill, SkillError, SkillInfo, SkillProvider};
use crate::runtime::{
    CheckOutcome, RuntimeConfig, SecurityCheck, StoreData, Vfs, dispatch_main_async,
    install_runtime_async_for,
};
use crate::stdlib::{OptionalPackage, Stdlib, capabilities};

type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

fn harness_stdlib() -> Stdlib {
    Stdlib::core()
        .with(OptionalPackage::Agents)
        .with(OptionalPackage::Skills)
}

/// Answers every run with `answer`, lists `listing`, and records what it was
/// asked to run.
struct FakeAgents {
    answer: Result<String, AgentCallError>,
    listing: Result<Vec<AgentInfo>, AgentCallError>,
    requests: Mutex<Vec<AgentRequest>>,
}

impl FakeAgents {
    fn answering(answer: &str) -> Arc<Self> {
        Arc::new(Self {
            answer: Ok(answer.to_string()),
            listing: Ok(two_agents()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn failing(error: AgentCallError) -> Arc<Self> {
        Arc::new(Self {
            answer: Err(error),
            listing: Ok(two_agents()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn listing(listing: Result<Vec<AgentInfo>, AgentCallError>) -> Arc<Self> {
        Arc::new(Self {
            answer: Ok(String::new()),
            listing,
            requests: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<AgentRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

impl AgentProvider for FakeAgents {
    fn run<'a>(&'a self, request: AgentRequest) -> Boxed<'a, Result<AgentOutcome, AgentCallError>> {
        self.requests.lock().expect("requests").push(request);
        let answer = self.answer.clone();
        Box::pin(async move {
            answer.map(|text| AgentOutcome {
                text,
                usage: Some(AgentUsage {
                    input_tokens: Some(3),
                    output_tokens: None,
                }),
            })
        })
    }

    fn agents<'a>(&'a self) -> Boxed<'a, Result<Vec<AgentInfo>, AgentCallError>> {
        let listing = self.listing.clone();
        Box::pin(async move { listing })
    }
}

fn two_agents() -> Vec<AgentInfo> {
    vec![
        AgentInfo {
            name: "researcher".to_string(),
            description: Some("Finds\nsources".to_string()),
        },
        AgentInfo {
            name: "deployer".to_string(),
            description: None,
        },
    ]
}

/// Two skills; `review` bundles one file. Records every name it is asked to
/// load and every file it is asked to read.
struct FakeSkills {
    loads: Mutex<Vec<String>>,
    reads: Mutex<Vec<(String, String)>>,
    files: Vec<String>,
}

impl FakeSkills {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            loads: Mutex::new(Vec::new()),
            reads: Mutex::new(Vec::new()),
            files: vec!["templates/report.md".to_string()],
        })
    }
}

impl SkillProvider for FakeSkills {
    fn list<'a>(&'a self) -> Boxed<'a, Result<Vec<SkillInfo>, SkillError>> {
        Box::pin(async {
            Ok(vec![
                SkillInfo {
                    name: "review".to_string(),
                    description: Some("Review a diff".to_string()),
                },
                SkillInfo {
                    name: "internal".to_string(),
                    description: None,
                },
                // Not one name: `load` would refuse it, so `list()` drops it.
                SkillInfo {
                    name: "team/review".to_string(),
                    description: None,
                },
            ])
        })
    }

    fn load<'a>(&'a self, name: &'a str) -> Boxed<'a, Result<Skill, SkillError>> {
        self.loads.lock().expect("loads").push(name.to_string());
        Box::pin(async move {
            match name {
                "review" => Ok(Skill {
                    name: "review".to_string(),
                    description: Some("Review a diff".to_string()),
                    content: "Read the diff twice.".to_string(),
                    files: self.files.clone(),
                }),
                "internal" => Ok(Skill {
                    name: "internal".to_string(),
                    description: None,
                    content: "Internal instructions.".to_string(),
                    files: vec!["templates/report.md".to_string()],
                }),
                _ => Err(SkillError::NotFound {
                    name: name.to_string(),
                }),
            }
        })
    }

    fn read_file<'a>(
        &'a self,
        name: &'a str,
        path: &'a str,
    ) -> Boxed<'a, Result<String, SkillError>> {
        self.reads
            .lock()
            .expect("reads")
            .push((name.to_string(), path.to_string()));
        Box::pin(async move {
            match (name, path) {
                ("review", "templates/report.md") => Ok("# Report".to_string()),
                ("internal", "templates/report.md") => Ok("# Internal".to_string()),
                _ => Err(SkillError::FileNotFound {
                    name: name.to_string(),
                    path: path.to_string(),
                }),
            }
        })
    }
}

/// Denies `capability` calls whose context field `field` equals `value`, and
/// records every context it is asked about.
struct DenyOne {
    field: &'static str,
    value: &'static str,
    contexts: Mutex<Vec<serde_json::Value>>,
}

impl DenyOne {
    fn new(field: &'static str, value: &'static str) -> Arc<Self> {
        Arc::new(Self {
            field,
            value,
            contexts: Mutex::new(Vec::new()),
        })
    }
}

impl SecurityCheck for DenyOne {
    fn check(&self, _caller: &str, _capability: &str, context: &serde_json::Value) -> CheckOutcome {
        self.contexts
            .lock()
            .expect("contexts")
            .push(context.clone());
        if context[self.field] == self.value {
            CheckOutcome::Deny {
                rule: None,
                reason: format!("policy denies {}", self.value),
            }
        } else {
            CheckOutcome::Allow { rule: None }
        }
    }
}

#[derive(Default)]
struct Harness {
    agents: Option<Arc<dyn AgentProvider>>,
    skills: Option<Arc<dyn SkillProvider>>,
    policy: Option<Arc<dyn SecurityCheck>>,
}

impl Harness {
    fn agents(mut self, agents: Arc<dyn AgentProvider>) -> Self {
        self.agents = Some(agents);
        self
    }

    fn skills(mut self, skills: Arc<dyn SkillProvider>) -> Self {
        self.skills = Some(skills);
        self
    }

    fn policy(mut self, policy: Arc<dyn SecurityCheck>) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Compile `source` under the harness set and run it; `main`'s result.
    async fn run(self, source: &str) -> wasmtime::Result<String> {
        let stdlib = harness_stdlib();
        let compiled = compile_with(source, stdlib).expect("compile clean");
        let cfg = RuntimeConfig::default();
        let engine = cfg.engine().expect("engine");
        let mut data = StoreData::with_vfs("test-run".into(), Vfs::tempdir().expect("tempdir"));
        data.install_type_info(compiled.type_info.clone());
        data.agent_provider = self.agents;
        data.skill_provider = self.skills;
        if let Some(policy) = self.policy {
            data.security_check = policy;
        }
        let mut store = cfg.store_async(&engine, data).expect("store");
        let module = wasmtime::Module::new(&engine, &compiled.wasm).expect("module");
        let mut linker = wasmtime::Linker::<StoreData>::new(&engine);
        install_runtime_async_for(&mut linker, &mut store, stdlib)
            .await
            .expect("install");
        let inst = linker
            .instantiate_async(&mut store, &module)
            .await
            .expect("instantiate");
        dispatch_main_async(&mut store, &inst)
            .await
            .map(Option::unwrap_or_default)
    }
}

/// `source` compiled by the engine front end against `stdlib`.
fn compile_with(
    source: &str,
    stdlib: Stdlib,
) -> Result<crate::CompiledScript, Vec<crate::Diagnostic>> {
    use crate::FrontEnd;
    let declarations = stdlib.package_declarations();
    let stdlib_refs: Vec<&crate::PackageDeclaration> = declarations.iter().collect();
    let parsed = crate::EngineFrontEnd.parse_script(source.to_owned(), crate::FileId(0));
    crate::compile::compile_parsed_script(parsed, "test.ts", &crate::script_request(&stdlib_refs))
        .map_err(|error| error.into_diagnostics(crate::FileId(0)))
}

/// `source` checked by the engine front end against `stdlib`.
fn typecheck_with(
    source: &str,
    stdlib: Stdlib,
) -> Result<Vec<crate::Diagnostic>, crate::CompileError> {
    use crate::FrontEnd;
    let declarations = stdlib.package_declarations();
    let stdlib_refs: Vec<&crate::PackageDeclaration> = declarations.iter().collect();
    let parsed = crate::EngineFrontEnd.parse_script(source.to_owned(), crate::FileId(0));
    crate::compile::check_parsed_script(parsed, &crate::script_request(&stdlib_refs))
}

fn compile_errors(source: &str, stdlib: Stdlib) -> Vec<String> {
    match compile_with(source, stdlib) {
        Ok(_) => Vec::new(),
        Err(diagnostics) => diagnostics
            .into_iter()
            .map(|d| format!("{} {}", d.message, d.help.join(" ")))
            .collect(),
    }
}

#[test]
fn a_disabled_package_is_not_available_in_this_harness() {
    for module in ["submilli:agents", "submilli:skills"] {
        let source =
            format!("import {{ list }} from \"{module}\";\nfunction main(): void {{ list(); }}\n");
        let errors = compile_errors(&source, Stdlib::core());
        assert!(
            errors
                .iter()
                .any(|e| e.contains(&format!("`{module}` is not available in this harness"))),
            "{errors:?}"
        );
        let parsed = crate::compile::parse_script(&source, crate::FileId(0));
        let imports = parsed.external_imports().expect("imports");
        assert!(
            imports.stdlib.contains(module),
            "{module} is stdlib, not a registry package"
        );
        assert!(imports.registry_packages.is_empty());
    }
}

#[test]
fn only_an_enabling_set_discovers_and_catalogs_the_packages() {
    let core_modules: Vec<String> = crate::packages::search("")
        .into_iter()
        .map(|m| m.name)
        .collect();
    let harness_modules: Vec<String> = harness_stdlib()
        .search("")
        .into_iter()
        .map(|m| m.name)
        .collect();
    for module in ["submilli:agents", "submilli:skills"] {
        assert!(
            !core_modules.iter().any(|m| m == module),
            "{core_modules:?}"
        );
        assert!(
            harness_modules.iter().any(|m| m == module),
            "{harness_modules:?}"
        );
        assert!(crate::packages::docs(module).is_none());
        assert!(harness_stdlib().docs(module).is_some());
    }
    for capability in ["agent.run", "skill.load"] {
        assert!(capabilities::find(capability).is_none());
        assert!(capabilities::find_for(harness_stdlib(), capability).is_some());
    }
    let agents_only = Stdlib::core().with(OptionalPackage::Agents);
    assert!(capabilities::find_for(agents_only, "agent.run").is_some());
    assert!(capabilities::find_for(agents_only, "skill.load").is_none());
}

/// `run<T>` has no default `T`: with nothing to supply it the call is an
/// error naming the text form, never an unchecked answer wearing a type.
#[test]
fn a_run_without_its_type_argument_names_the_text_form() {
    let errors = compile_errors(
        "import agents from \"submilli:agents\";\n\
         function main(): void { agents.run(\"r\", \"go\"); }\n",
        harness_stdlib(),
    );
    assert!(
        errors
            .iter()
            .any(|e| e.contains("`agents.run` needs its type argument")),
        "{errors:?}"
    );
}

/// An expected type that supplies `T` makes the run typed: the schema of
/// `Verdict` is sent and the answer is checked against it.
#[tokio::test]
async fn a_run_whose_type_comes_from_the_binding_is_typed() {
    let agents = FakeAgents::answering(r#"{"label": "ok"}"#);
    let out = Harness::default()
        .agents(agents.clone())
        .run(
            r#"import agents from "submilli:agents";
               interface Verdict { label: string; }
               function main(): string { const v: Verdict = agents.run("r", "go"); return v.label; }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "ok");
    let schema = agents.requests()[0]
        .schema
        .clone()
        .expect("a run typed by its binding sends the schema");
    assert!(schema.contains("\"label\""), "{schema}");
}

/// `runText` sends a program's own schema unchanged and returns the answer as
/// text, unparsed and unchecked.
#[tokio::test]
async fn run_text_sends_a_written_schema_and_returns_the_text() {
    let agents = FakeAgents::answering("not json at all");
    let out = Harness::default()
        .agents(agents.clone())
        .run(
            r#"import agents from "submilli:agents";
               function main(): string { return agents.runText("r", "go", "{\"type\":\"object\"}"); }"#,
        )
        .await
        .expect("a text answer is never parsed");
    assert_eq!(out, "not json at all");
    assert_eq!(
        agents.requests()[0].schema.as_deref(),
        Some("{\"type\":\"object\"}")
    );
}

/// A written schema must be a JSON Schema document; anything else is a
/// catchable `TypeError` naming `runText`, and nothing reaches the harness.
#[tokio::test]
async fn run_text_refuses_a_schema_that_is_not_a_json_schema() {
    let agents = FakeAgents::answering("unused");
    let out = Harness::default()
        .agents(agents.clone())
        .run(
            r#"import agents from "submilli:agents";
               function main(): string {
                 try { agents.runText("r", "go", "42"); return "sent"; }
                 catch (e) { return (e instanceof TypeError ? "TypeError:" : "other:") + e.message; }
               }"#,
        )
        .await
        .expect("program completes");
    assert!(
        out.starts_with("TypeError:agents.runText: `schema` is not a JSON Schema"),
        "{out}"
    );
    assert!(agents.requests().is_empty(), "nothing reached the harness");
}

/// `run<T>` takes the agent and the input: nothing else. The JSON Schema it
/// sends travels in the type descriptor of `T`, never as an argument, so a
/// written one hits the ordinary arity error.
#[test]
fn a_written_schema_argument_is_refused() {
    let errors = compile_errors(
        "import agents from \"submilli:agents\";\n\
         interface Verdict { label: string; }\n\
         function main(): void { agents.run<Verdict>(\"researcher\", \"go\", \"{}\"); }\n",
        harness_stdlib(),
    );
    assert!(
        errors
            .iter()
            .any(|e| e.contains("Expected 2 arguments, but got 3.")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn an_untyped_run_returns_the_agents_text() {
    let agents = FakeAgents::answering("found three sources");
    let out = Harness::default()
        .agents(agents.clone())
        .run(
            r#"import agents from "submilli:agents";
               function main(): string { return agents.runText("researcher", "find sources"); }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "found three sources");
    assert_eq!(
        agents.requests(),
        [AgentRequest {
            agent: "researcher".to_string(),
            input: "find sources".to_string(),
            schema: None,
            caller: "main".to_string(),
        }]
    );
}

#[tokio::test]
async fn a_typed_run_sends_a_schema_and_checks_the_answer() {
    let agents = FakeAgents::answering(r#"{"score": 7, "summary": "fine"}"#);
    let out = Harness::default()
        .agents(agents.clone())
        .run(
            r#"import agents from "submilli:agents";
               interface Review { score: number; summary: string }
               function main(): string {
                 const review = agents.run<Review>("researcher", "review it");
                 return review.summary + " " + String(review.score);
               }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "fine 7");
    let schema = agents.requests()[0].schema.clone().expect("a schema");
    assert!(schema.contains("\"score\""), "{schema}");
}

#[tokio::test]
async fn a_typed_run_throws_when_the_answer_does_not_match() {
    let out = Harness::default()
        .agents(FakeAgents::answering(r#"{"score": "high"}"#))
        .run(
            r#"import agents from "submilli:agents";
               interface Review { score: number }
               function main(): string {
                 try {
                   agents.run<Review>("researcher", "review it");
                   return "accepted";
                 } catch (e: TypeError) {
                   return e.message;
                 }
               }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(
        out,
        "agents.run(\"researcher\"): the agent's answer does not match `Review`"
    );
}

/// SUB-2084: a mismatched answer's `TypeError` names the type, never a key
/// the agent wrote, so agent output does not reach the message.
#[tokio::test]
async fn a_mismatched_run_never_names_a_key_of_the_answer() {
    let out = Harness::default()
        .agents(FakeAgents::answering(r#"{"sk-live-SECRET": "high"}"#))
        .run(
            r#"import agents from "submilli:agents";
               function main(): string {
                 try {
                   agents.run<Record<string, number>>("researcher", "score it");
                   return "accepted";
                 } catch (e: TypeError) {
                   return e.message;
                 }
               }"#,
        )
        .await
        .expect("program completes");
    assert!(!out.contains("sk-live"), "{out}");
    assert_eq!(
        out,
        "agents.run(\"researcher\"): the agent's answer does not match `{ [key: string]: number }`"
    );
}

/// A generic forwards its own `T` into `agents.run<T>`: the caller's type is
/// what is asked for and what the answer is checked against.
#[tokio::test]
async fn a_generic_forwards_its_type_to_run() {
    let agents = FakeAgents::answering(r#"{"score": 7}"#);
    let out = Harness::default()
        .agents(agents.clone())
        .run(
            r#"import agents from "submilli:agents";
               interface Review { score: number }
               interface Other { label: string }
               function ask<T>(input: string): T { return agents.run<T>("researcher", input); }
               function main(): string {
                 const review = ask<Review>("review it");
                 try { ask<Other>("again"); return "accepted"; }
                 catch (e: TypeError) { return String(review.score) + "|" + e.message; }
               }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(
        out,
        "7|agents.run(\"researcher\"): the agent's answer does not match `Other`"
    );
    let schemas: Vec<String> = agents
        .requests()
        .iter()
        .map(|request| {
            request
                .schema
                .clone()
                .expect("a forwarded run sends a schema")
        })
        .collect();
    assert!(schemas[0].contains("\"score\""), "{schemas:?}");
    assert!(schemas[1].contains("\"label\""), "{schemas:?}");
}

#[tokio::test]
async fn a_denied_run_never_reaches_the_harness() {
    let agents = FakeAgents::answering("deployed");
    let policy = DenyOne::new("agent", "deployer");
    let out = Harness::default()
        .agents(agents.clone())
        .policy(policy.clone())
        .run(
            r#"import agents from "submilli:agents";
               function main(): string {
                 try {
                   agents.runText("deployer", "ship it");
                   return "ran";
                 } catch (e: PermissionDeniedError) {
                   return "denied";
                 }
               }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "denied");
    assert!(agents.requests().is_empty());
    let contexts = policy.contexts.lock().expect("contexts").clone();
    assert_eq!(contexts, [serde_json::json!({ "agent": "deployer" })]);
}

#[tokio::test]
async fn list_leaves_out_the_agents_the_caller_may_not_run() {
    let out = Harness::default()
        .agents(FakeAgents::answering(""))
        .policy(DenyOne::new("agent", "deployer"))
        .run(
            r#"import agents from "submilli:agents";
               function main(): string {
                 return agents.list().map((a) => a.name + ":" + (a.description ?? "-")).join(",");
               }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "researcher:Finds sources");
}

#[tokio::test]
async fn agent_and_skill_values_stringify_their_properties() {
    let agents = Harness::default()
        .agents(FakeAgents::answering(""))
        .run(
            r#"import agents from "submilli:agents";
               function main(): string { return JSON.stringify(agents.list()[0])!; }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(
        agents,
        r#"{"description":"Finds sources","name":"researcher"}"#
    );
    let skills = Harness::default()
        .skills(FakeSkills::new())
        .run(
            r#"import skills from "submilli:skills";
               function main(): string {
                 return JSON.stringify(skills.list()[0])! + "|" + JSON.stringify(skills.load("review"))!;
               }"#,
        )
        .await
        .expect("program completes");
    let (info, skill) = skills.split_once('|').expect("two values");
    let info: serde_json::Value = serde_json::from_str(info).expect("JSON");
    let skill: serde_json::Value = serde_json::from_str(skill).expect("JSON");
    assert_eq!(info["name"], "review", "{info}");
    assert_eq!(skill["name"], "review", "{skill}");
    assert_eq!(skill["content"], "Read the diff twice.", "{skill}");
}

#[tokio::test]
async fn harness_failures_and_a_missing_provider_are_catchable() {
    let source = r#"import agents from "submilli:agents";
        function main(): string {
          try { agents.runText("researcher", "go"); return "ran"; }
          catch (e) { return e.message; }
        }"#;
    let failed = Harness::default()
        .agents(FakeAgents::failing(AgentCallError::Failed {
            agent: "researcher".to_string(),
            message: "step limit reached".to_string(),
        }))
        .run(source)
        .await
        .expect("program completes");
    assert_eq!(
        failed,
        "agents.runText: agent `researcher` failed: step limit reached"
    );

    let unconfigured = Harness::default()
        .run(source)
        .await
        .expect("program completes");
    assert!(
        unconfigured.contains("no agent provider is configured"),
        "{unconfigured}"
    );
}

#[tokio::test]
async fn skills_list_load_and_read_files() {
    let skills = FakeSkills::new();
    let out = Harness::default()
        .skills(skills.clone())
        .policy(DenyOne::new("name", "internal"))
        .run(
            r#"import skills from "submilli:skills";
               function main(): string {
                 const names = skills.list().map((s) => s.name).join(",");
                 const review = skills.load("review");
                 const report = review.readFile(review.files[0]);
                 return names + "|" + review.content + "|" + report;
               }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "review|Read the diff twice.|# Report");
    assert_eq!(
        *skills.reads.lock().expect("reads"),
        [("review".to_string(), "templates/report.md".to_string())]
    );
}

#[tokio::test]
async fn skill_read_file_uses_its_receiver_and_reports_missing_files() {
    let skills = FakeSkills::new();
    let out = Harness::default()
        .skills(skills.clone())
        .run(
            r#"import skills from "submilli:skills";
               import { Skill } from "submilli:skills";
               function report(skill: Skill): string { return skill.readFile("templates/report.md"); }
               function main(): string {
                 const review = skills.load("review");
                 const internal = skills.load("internal");
                 const reports = report(review) + "|" + report(internal);
                 try { review.readFile("missing.md"); return "unexpected"; }
                 catch (e) { if (e instanceof Error) return reports + "|" + e.message; throw e; }
               }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(
        out,
        "# Report|# Internal|skills.readFile: skill `review` has no file `missing.md`"
    );
    assert_eq!(
        *skills.reads.lock().expect("reads"),
        [
            ("review".to_string(), "templates/report.md".to_string()),
            ("internal".to_string(), "templates/report.md".to_string()),
            ("review".to_string(), "missing.md".to_string()),
        ]
    );
}

#[test]
fn read_file_is_available_only_on_a_loaded_skill() {
    let errors = compile_errors(
        r#"import skills from "submilli:skills";
           function main(): string { return skills.readFile("review", "templates/report.md"); }"#,
        harness_stdlib(),
    );
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|error| error.contains("readFile")));
}

#[tokio::test]
async fn skill_files_are_not_capped_and_invalid_paths_are_omitted() {
    let many_files: Vec<String> = (0..1024).map(|i| format!("references/{i}.md")).collect();
    let cases = [
        (Vec::new(), Vec::new()),
        (many_files.clone(), many_files),
        (
            vec![
                "../secret".to_string(),
                "/absolute".to_string(),
                "a\\b".to_string(),
                "a:b".to_string(),
                "a//b".to_string(),
                "a\0b".to_string(),
                "a".repeat(4097),
                "references/✓.md".to_string(),
                "a".repeat(4096),
            ],
            vec!["references/✓.md".to_string(), "a".repeat(4096)],
        ),
    ];
    for (files, expected) in cases {
        let mut skills = FakeSkills::new();
        Arc::get_mut(&mut skills).expect("sole owner").files = files;
        let out = Harness::default()
            .skills(skills.clone())
            .run(
                r#"import skills from "submilli:skills";
               function main(): string { return JSON.stringify(skills.load("review"))!; }"#,
            )
            .await
            .expect("program completes");
        let loaded: serde_json::Value = serde_json::from_str(&out).expect("JSON");
        assert_eq!(loaded["files"], serde_json::json!(expected));
        assert!(loaded.get("filesTruncated").is_none());
        assert!(
            skills.reads.lock().expect("reads").is_empty(),
            "load must not read bundled contents"
        );
    }
}

#[tokio::test]
async fn a_skill_converts_to_a_string_by_its_interface() {
    let out = Harness::default()
        .skills(FakeSkills::new())
        .run(
            r#"import skills from "submilli:skills";
           function main(): string { return String(skills.load("review")); }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "[object Skill]");
}

#[tokio::test]
async fn loading_a_skill_does_not_expose_its_files_on_the_filesystem() {
    let out = Harness::default()
        .skills(FakeSkills::new())
        .run(
            r#"import skills from "submilli:skills";
           import fs from "submilli:fs";
           function main(): string {
             const skill = skills.load("review");
             const path = skill.files[0];
             if (fs.exists(path) || fs.exists("/review/" + path) || fs.info().mounts.length !== 0) {
               return "exposed";
             }
             return skill.readFile(path);
           }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "# Report");
}

#[test]
fn older_skill_payloads_have_an_empty_file_listing() {
    let skill: Skill =
        serde_json::from_str(r#"{"name":"review","description":null,"content":"Review"}"#)
            .expect("old provider or journal payload");
    assert!(skill.files.is_empty());
}

#[tokio::test]
async fn read_file_is_gated_by_the_skill_and_refuses_paths_outside_it() {
    struct DenySecondCall(std::sync::atomic::AtomicUsize);
    impl SecurityCheck for DenySecondCall {
        fn check(
            &self,
            _caller: &str,
            capability: &str,
            context: &serde_json::Value,
        ) -> CheckOutcome {
            assert_eq!(capability, "skill.load");
            assert_eq!(context["name"], "review");
            if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                CheckOutcome::Deny {
                    rule: None,
                    reason: "read denied".to_string(),
                }
            } else {
                CheckOutcome::Allow { rule: None }
            }
        }
    }
    let policy = Arc::new(DenySecondCall(std::sync::atomic::AtomicUsize::new(0)));
    let skills = FakeSkills::new();
    let out = Harness::default()
        .skills(skills.clone())
        .policy(policy.clone())
        .run(
            r#"import skills from "submilli:skills";
               function main(): string {
                 let out = "";
                 const review = skills.load("review");
                 try { review.readFile("templates/report.md"); out += "read "; }
                 catch (e: PermissionDeniedError) { out += "denied "; }
                 try { review.readFile("../secrets"); out += "escaped"; }
                 catch (e: RangeError) { out += "range"; }
                 return out;
               }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "denied range");
    assert_eq!(policy.0.load(std::sync::atomic::Ordering::SeqCst), 3);
    assert!(
        skills.reads.lock().expect("reads").is_empty(),
        "neither call may reach the harness"
    );
}

#[test]
fn an_unknown_type_argument_is_refused_in_agents_words() {
    let errors = compile_errors(
        "import agents from \"submilli:agents\";\n\
         function main(): void { agents.run<unknown>(\"researcher\", \"go\"); }\n",
        harness_stdlib(),
    );
    assert!(
        errors.iter().any(
            |e| e.contains("`agents.run<unknown>` would not verify anything")
                && e.contains("agents.run<Report>(agent, input)")
        ),
        "{errors:?}"
    );
}

#[test]
fn a_parsed_script_typechecks_against_an_enabling_set() {
    let source = "import { list } from \"submilli:skills\";\nfunction main(): void { list(); }\n";
    typecheck_with(source, harness_stdlib()).expect("skills is available");
    assert!(typecheck_with(source, Stdlib::core()).is_err());
}

#[test]
fn a_package_compiles_against_an_enabling_set() {
    let source = "import { list } from \"submilli:agents\";\n\
                  export function names(): string[] { return list().map((a) => a.name); }\n";
    let modules = [crate::PackageSourceModule {
        path: crate::ModulePath::from("lib"),
        source,
    }];
    let declarations = harness_stdlib().package_declarations();
    let stdlib_refs: Vec<&crate::PackageDeclaration> = declarations.iter().collect();
    let sources = crate::compile::package_sources(&modules).unwrap();
    let package_modules = crate::compile::package_modules(&sources);
    let runtime = crate::runtime_declarations();
    let root = crate::ModulePath::from("lib");
    crate::compile::compile_package_request(
        &crate::EngineFrontEnd,
        &crate::PackageRequest {
            name: "@pied-piper/fanout",
            root_module: &root,
            modules: &package_modules,
            sources: &sources,
            prelude: runtime.prelude,
            host: runtime.host,
            stdlib: &stdlib_refs,
            dependencies: &[],
            transitive: &[],
            config: None,
            surface: crate::PackageSurface::Public,
        },
    )
    .expect("agents is importable");
    assert!(
        crate::compile::compile_package_with_transitive_checked(
            "@pied-piper/fanout",
            crate::ModulePath::from("lib"),
            &modules,
            &[],
            &[],
        )
        .is_err()
    );
}

#[tokio::test]
async fn a_typed_run_with_a_prose_answer_throws_a_syntax_error() {
    let out = Harness::default()
        .agents(FakeAgents::answering("Sure, here is the report"))
        .run(
            r#"import agents from "submilli:agents";
               interface Review { score: number }
               function main(): string {
                 try {
                   agents.run<Review>("researcher", "review it");
                   return "accepted";
                 } catch (e: SyntaxError) {
                   return "not json";
                 }
               }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "not json");
}

#[tokio::test]
async fn an_empty_or_failed_listing_is_what_the_program_sees() {
    let empty = Harness::default()
        .agents(FakeAgents::listing(Ok(Vec::new())))
        .run(
            r#"import agents from "submilli:agents";
               function main(): string { return String(agents.list().length); }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(empty, "0");

    let failed = Harness::default()
        .agents(FakeAgents::listing(Err(AgentCallError::Failed {
            agent: String::new(),
            message: "catalog unavailable".to_string(),
        })))
        .run(
            r#"import agents from "submilli:agents";
               function main(): string {
                 try { agents.list(); return "listed"; } catch (e) { return e.message; }
               }"#,
        )
        .await
        .expect("program completes");
    assert!(failed.contains("catalog unavailable"), "{failed}");
}

#[tokio::test]
async fn a_skill_name_that_is_not_one_segment_never_reaches_the_harness() {
    let skills = FakeSkills::new();
    let out = Harness::default()
        .skills(skills.clone())
        .run(
            r#"import skills from "submilli:skills";
               function main(): string {
                 let out = "";
                 for (const name of ["../other", "a/b", "", ".."]) {
                   try { skills.load(name); out += "loaded "; }
                   catch (e: RangeError) { out += "range "; }
                 }
                 return out;
               }"#,
        )
        .await
        .expect("program completes");
    assert_eq!(out, "range range range range ");
    assert!(skills.loads.lock().expect("loads").is_empty());
    assert!(skills.reads.lock().expect("reads").is_empty());
}

#[tokio::test]
async fn an_unknown_skill_and_a_missing_provider_are_catchable() {
    let source = r#"import skills from "submilli:skills";
        function main(): string {
          try { skills.load("nope"); return "loaded"; } catch (e) { return e.message; }
        }"#;
    let unknown = Harness::default()
        .skills(FakeSkills::new())
        .run(source)
        .await
        .expect("program completes");
    assert_eq!(
        unknown,
        "skills.load: no skill named `nope`; call `list()` for the skills you may load"
    );

    let unconfigured = Harness::default()
        .run(source)
        .await
        .expect("program completes");
    assert!(
        unconfigured.contains("no skill provider is configured"),
        "{unconfigured}"
    );
}

#[tokio::test]
async fn a_namespaced_skill_name_reaches_the_harness() {
    let skills = FakeSkills::new();
    let out = Harness::default()
        .skills(skills.clone())
        .run(
            r#"import skills from "submilli:skills";
               function main(): string {
                 try { skills.load("plugin:review"); return "loaded"; } catch (e) { return e.message; }
               }"#,
        )
        .await
        .expect("program completes");
    assert!(out.contains("no skill named `plugin:review`"), "{out}");
    assert_eq!(*skills.loads.lock().expect("loads"), ["plugin:review"]);
}

/// Answers every load with the `review` skill, whatever was asked for.
struct CaseFoldingSkills;

impl SkillProvider for CaseFoldingSkills {
    fn list<'a>(&'a self) -> Boxed<'a, Result<Vec<SkillInfo>, SkillError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn load<'a>(&'a self, _name: &'a str) -> Boxed<'a, Result<Skill, SkillError>> {
        Box::pin(async {
            Ok(Skill {
                name: "review".to_string(),
                description: None,
                content: "Read the diff twice.".to_string(),
                files: Vec::new(),
            })
        })
    }

    fn read_file<'a>(
        &'a self,
        _name: &'a str,
        _path: &'a str,
    ) -> Boxed<'a, Result<String, SkillError>> {
        Box::pin(async { Ok(String::new()) })
    }
}

/// The policy decided on the name the program wrote, so a skill answered under
/// another name is refused rather than handed over.
#[tokio::test]
async fn a_skill_answered_under_another_name_is_refused() {
    let out = Harness::default()
        .skills(Arc::new(CaseFoldingSkills))
        .policy(DenyOne::new("name", "review"))
        .run(
            r#"import skills from "submilli:skills";
               function main(): string {
                 try { return skills.load("Review").content; } catch (e) { return e.message; }
               }"#,
        )
        .await
        .expect("program completes");
    assert!(out.contains("with a different skill"), "{out}");
}

#[tokio::test]
async fn an_oversized_name_is_refused_with_a_short_message() {
    let out = Harness::default()
        .skills(FakeSkills::new())
        .run(
            r#"import skills from "submilli:skills";
               function main(): string {
                 try { skills.load("x".repeat(5000)); return "loaded"; }
                 catch (e: RangeError) { return e.message; }
               }"#,
        )
        .await
        .expect("program completes");
    assert!(out.contains("at most 4096 bytes"), "{out}");
    assert!(out.len() < 600, "{}", out.len());
}

#[tokio::test]
async fn agent_listing_objects_preserve_shape_and_identity() {
    let result = Harness::default()
        .agents(FakeAgents::listing(Ok(two_agents())))
        .run(
            r#"
        import * as agents from "submilli:agents";
        function same(a: unknown, b: unknown): boolean { return a === b; }
        function main(): string {
            const item = agents.list()[0];
            const absent = agents.list()[1];
            assert(absent.description === undefined, "missing description value");
            assert(Object.keys(absent).includes("description"), "missing description retains key");
            assert(!JSON.stringify(absent).includes("description"), "JSON omits undefined description");
            const record = item as unknown as Record<string, unknown>;
            const subset = item as { name: string };
            assert(same(record, item) && same(subset, item), "identity");
            assert(record["name"] === item.name, "indexed name");
            assert(Object.keys(item).sort().join(",") === "description,name", "present fields");
            return "ok";
        }
    "#,
        )
        .await
        .unwrap();
    assert_eq!(result, "ok");
}

#[tokio::test]
async fn skill_listing_objects_are_structural() {
    let result = Harness::default()
        .skills(FakeSkills::new())
        .run(
            r#"
        import * as skills from "submilli:skills";
        function same(a: unknown, b: unknown): boolean { return a === b; }
        function main(): string {
            const item = skills.list()[0];
            const absent = skills.list()[1];
            assert(absent.description === undefined, "missing description value");
            assert(Object.keys(absent).includes("description"), "missing description retains key");
            assert(!JSON.stringify(absent).includes("description"), "JSON omits undefined description");
            const record = item as unknown as Record<string, unknown>;
            assert(same(record, item), "identity");
            assert(record["name"] === item.name, "indexed name");
            assert(Object.keys(item).sort().join(",") === "description,name", "present fields");
            return "ok";
        }
    "#,
        )
        .await
        .unwrap();
    assert_eq!(result, "ok");
}

#[test]
fn loaded_skill_cannot_be_used_as_a_shape() {
    let errors = compile_errors(
        r#"
        import * as skills from "submilli:skills";
        function main(): void {
            const info: skills.SkillInfo = skills.load("review");
            console.log(info.name);
        }
    "#,
        harness_stdlib(),
    );
    assert!(
        errors
            .iter()
            .any(|error| error.contains("Type 'Skill' is not assignable to type 'SkillInfo'.")),
        "{errors:?}"
    );
}
