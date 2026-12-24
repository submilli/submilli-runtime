//! Renders the LLM-facing `execute` tool description — the "system prompt" the
//! MCP server hands its caller. The text lives in `llm-prompt.md`; this
//! crate extracts the prompt body and resolves its placeholders (`{sandbox}`,
//! `{http_access}`, `{builtins}`) against the compiler and a blueprint's policy.
//!
//! Shared so the server (which serves it) and the CLI (which prints it for
//! debugging) can't drift apart.

use crate::docs_scope::DocsScope;
use interpreter::stdlib::capabilities;
use submilli_blueprint::{Action, Blueprint, DefaultAction, FieldMatch, FilterExpr};

/// The canonical LLM-facing prompt, embedded at build time. We serve its
/// `## The prompt` section as the `execute` tool description.
const LLM_PROMPT_DOC: &str = include_str!("../llm-prompt.md");

/// The caller id of the user's script — the one the prompt describes.
const MAIN_CALLER: &str = "main";

/// The stdlib module whose capabilities gate outbound HTTP.
const HTTP_MODULE: &str = "submilli:http";

/// Descriptions for the discovery tools every LLM-facing surface exposes —
/// the MCP tools reference these directly in their `#[tool]` attributes, and
/// the REST prompt endpoint serves them so the HTTP harness teaches
/// its model the same thing. Keep them here, not inline, so the two surfaces
/// can't drift.
pub mod tools {
    pub const PACKAGES_INDEX: &str = "Read package readmes and function descriptions for names: string[]. Fetch selected declarations with packages__functions.";
    pub const PACKAGES_FUNCTIONS: &str = "Fetch function or type declarations and all referenced package types. Supply requests: [{name, functions}] to select from multiple packages in one call.";

    pub const PACKAGES_SEARCH: &str = "Search available packages by name, description, or exported \
        symbol name — stdlib modules (e.g. \"submilli:crypto\"), this blueprint's declared registry \
        packages (e.g. \"@submilli/github\"), and its discovered @mcp/<server> packages (results \
        tagged with a \"source\" of \"host\", \"registry\", or \"mcp\"). An empty query lists every \
        available package. A query matching nothing returns the available-package catalog and a \
        pointer to the built-ins tool rather than an empty list.";

    pub const PACKAGES_DOCS: &str = "Read documentation and TypeScript declarations for `names: string[]` \
        in one call. Before your first program, fetch every module or package you will import; \
        use the returned signatures rather than guessing Node or TypeScript APIs. Returns \
        { results: [{ name, found, text }] } in request order, retaining duplicates. Unknown \
        names have found=false and an explanation in text; other entries still succeed. \
        Accepts stdlib names (e.g. submilli:fs), registry packages, @mcp/<server>, and built-ins \
        (e.g. Temporal, used without an import). A bare stdlib name such as fs resolves when \
        visible and its text identifies the canonical import name submilli:fs.";

    pub const BUILTINS_LIST: &str = "List the language built-ins that are always in scope without \
        an `import`, returning { types, namespaces }. Use this to discover names before fetching \
        their declarations. Built-in namespaces such as Temporal and JSON must be used directly, \
        not imported.";

    pub const BUILTINS_DOCS: &str = "Return TypeScript `.d.ts`-style declarations for one or more \
        language built-ins — the globals always in scope without an `import` (e.g. \"Array\", \
        \"Map\", \"Temporal\", \"JSON\"). Their signatures are a strict subset and differ from \
        Node/TS in places, so fetch the names you intend to use. A dotted member path (e.g. \
        \"Temporal.Instant\") returns just that member — much smaller than the whole namespace, \
        so prefer it when you know the member you want. Unknown names return an { error } entry \
        rather than failing. A package name asked here returns an { error } naming the \
        package-docs call to make; use that tool for importable modules.";

    /// For harnesses exposing built-ins as one tool (name omitted ⇒ list).
    pub const BUILTINS_MERGED: &str = "Without a name, list the language built-ins always in scope \
        without an `import` ({ types, namespaces }); with one, return its TypeScript `.d.ts`-style \
        declarations. Their signatures are a strict subset and differ from Node/TS in places (no \
        `Date` — use `Temporal`), so fetch the names you intend to use before relying on a method. \
        Built-in namespaces such as Temporal and JSON are used directly, never imported. A dotted \
        member path (e.g. \"Temporal.Instant\") returns just that member rather than the whole \
        namespace. A package name asked here returns an { error } naming the package-docs call to \
        make; use that tool for importable packages.";

    pub const LAST_RUN: &str = "Return the most recent execution's result and FULL console \
        (un-suppressed) for this session. Use it to read debug output after a successful run, \
        which the execute result omits. Takes no arguments.";
}

/// Extract the prompt body — the text under the `## The prompt` heading, up to
/// the next horizontal rule. Falls back to the whole doc if the markers move.
pub fn prompt_template() -> &'static str {
    let body = LLM_PROMPT_DOC
        .split_once("\n## The prompt")
        .map_or(LLM_PROMPT_DOC, |(_, rest)| rest);
    body.split("\n---").next().unwrap_or(body).trim()
}

const FUNCTION_DOCS_GUIDANCE: &str = " Then call `submilli__typescript__packages__functions` with `requests: [{name, functions}]` to fetch the functions you will use and their referenced types; the package docs above are an index, not signatures.";

/// Discovery vocabulary exposed by the consumer of the prompt.
#[derive(Clone, Copy)]
pub enum PromptSurface {
    Mcp,
    Rest,
}

/// The `execute` tool description for a blueprint: the canonical prompt with
/// policy-dependent library listings and guidance resolved.
pub fn execute_tool_description(blueprint: &Blueprint, surface: PromptSurface) -> String {
    execute_tool_description_with_function_docs(blueprint, surface, false)
}

/// Render discovery instructions for clients exposing selective function docs.
pub fn execute_tool_description_with_function_docs(
    blueprint: &Blueprint,
    surface: PromptSurface,
    function_docs: bool,
) -> String {
    let scope = DocsScope::for_blueprint(blueprint, &[]);
    let http_visible = scope.allows(HTTP_MODULE);
    let sandbox = if scope.allows("submilli:fs") || scope.allows("submilli:code") {
        format!(
            "Sandbox: File system {}. Working directory: {}{}.",
            vfs_mode_phrase(&blueprint.vfs),
            blueprint.vfs.cwd(),
            if blueprint.vfs.cwd().contains("${") {
                " (resolved per session)"
            } else {
                ""
            }
        )
    } else {
        String::new()
    };
    let http_access = if http_visible {
        format!(
            "Network (`submilli:http`): {}.",
            http_access_phrase(blueprint, http_visible, surface)
        )
    } else {
        String::new()
    };
    let [search, docs, builtins] = surface.discovery_tools();
    let description = prompt_template()
        .replace("{stdlib_modules}", &stdlib_modules_phrase(&scope))
        .replace("{sandbox}", &sandbox)
        .replace(
            "{http_guidance}",
            if http_visible { HTTP_GUIDANCE } else { "" },
        )
        .replace("{http_access}", &http_access)
        .replace(
            "{llm_guidance}",
            if scope.allows("submilli:llm") {
                LLM_GUIDANCE
            } else {
                ""
            },
        )
        .replace(
            "{session_guidance}",
            if scope.allows("submilli:session") {
                SESSION_GUIDANCE
            } else {
                ""
            },
        )
        .replace(
            "{embedding_guidance}",
            if scope.allows("submilli:embedding") {
                EMBEDDING_GUIDANCE
            } else {
                ""
            },
        )
        .replace("{builtins}", &builtins_phrase())
        .replace("{mcp_packages}", &mcp_packages_phrase(blueprint))
        .replace(
            "{tools_package}",
            // Only a REST session can suspend at a tool call, so MCP never offers them.
            if matches!(surface, PromptSurface::Rest) && scope.tools().is_available() {
                TOOLS_GUIDANCE
            } else {
                ""
            },
        )
        .replace(
            "{approval_guidance}",
            // Only a REST session can wait for an approver; MCP refuses the call.
            if matches!(surface, PromptSurface::Rest) && blueprint.asks() {
                APPROVAL_GUIDANCE
            } else {
                ""
            },
        )
        .replace("{t_search}", search)
        .replace(
            "{function_docs}",
            if function_docs {
                FUNCTION_DOCS_GUIDANCE
            } else {
                ""
            },
        )
        .replace("{t_docs}", docs)
        .replace("{t_builtins_docs}", builtins)
        .replace(
            "{git_package}",
            if scope.allows("submilli:git") {
                GIT_GUIDANCE
            } else {
                ""
            },
        );
    collapse_blank_lines(&description)
}

/// Each conditional block's placeholder sits on its own template line, so one
/// that resolves to nothing leaves a run of blank lines behind; a paragraph
/// break is one. A Windows checkout may give the template CRLF line breaks,
/// which come out as LF.
fn collapse_blank_lines(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let mut out = String::with_capacity(text.len());
    let mut newlines = 0;
    for ch in text.trim().chars() {
        if ch == '\n' {
            newlines += 1;
            if newlines > 2 {
                continue;
            }
        } else {
            newlines = 0;
        }
        out.push(ch);
    }
    out
}

const TOOLS_GUIDANCE: &str = "The application may offer its own tools as the `@tools` package. \
Call `{t_search}` with `@tools` to see whether this session has them, and `{t_docs}` for their \
signatures, then `import tools from \"@tools\"`. The application answers each call, which may \
take a while: a call it refuses throws `PermissionDeniedError`, one it fails throws `Error`, \
and one it does not answer in time throws `TimeoutError`.";

const APPROVAL_GUIDANCE: &str = "Some calls under this blueprint need approval before \
they run. In a session, the person you are working for, or an administrator, decides, and the \
call waits until they do. Approved, it runs as usual. Declined, or not decided in time, it throws \
`PermissionDeniedError`, and that answer is final like any denial. A one-off execute can't wait, \
so there such a call throws `PermissionDeniedError` at once.";

const GIT_GUIDANCE: &str = "Git is available as `submilli:git`. Read its package docs before use. \
    Opening a repository requires `git.open`, inspection requires `git.read`, and staging, \
    branching, and remote configuration require `git.write`. init, clone, fetch/pull, push, and commit \
    require their respective Git capabilities. A repository handle does not carry those grants. \
    `clone` defaults to shallow single-branch history (`depth: 50`, `singleBranch: true`), and \
    initial `fetch` into an empty repository defaults to shallow history (`depth: 50`), while \
    later `fetch` and `pull` preserve existing shallow or full history; pass `{ depth }` or `{ full: false }` \
    for a shallow fetch, `{ singleBranch: false }` on `clone` to fetch all remote branches, or \
    `{ full: true }` for full history (unshallowing a shallow repository, and fetching all branches on `clone` unless `branch` or `singleBranch: true` is specified). \
    Force push is not supported.";

const LLM_GUIDANCE: &str = r#"Model calls (`submilli:llm`): `text(model, prompt)` returns a
`Completion<string>` — `{ ok: true, value }` or `{ ok: false, reason, message }`
— so check `ok` before reading `value`; `texts(model, prompts)` returns one per
prompt. For a checked value write the type: `call<T>(model, prompt)` sends a
schema for `T` and returns `Completion<T>` with `value` checked field by field;
a response that is not JSON or does not fit `T` is `ok: false` with
`reason: "invalid-output"`, never a throw. `call` needs `T`: write it, or let
the expected type supply it. `batch<T>(model, prompts)` returns one
`Completion<T>` per prompt, positionally, each checked on its own, at a bounded
concurrency. `text` and `call` take a last optional `files` (paths of PDFs,
images or text files to send with the prompt; each needs `fs.read`); in `texts`
and `batch` a prompt may be `{ prompt, files }` to send its own files. `ok` is not "nothing threw": a truncated or filtered text
completion is `ok: false` **and still carries `text`**, so
`if (!r.ok) continue` drops usable output. Token counts may be absent:
indeterminate, not free.
Models are operator-declared — `models()` lists them, and `contextWindow` /
`description` are absent when undeclared, so filtering drops those."#;

const EMBEDDING_GUIDANCE: &str = r#"Embeddings (`submilli:embedding`): `embed(model, texts, purpose)` turns
text into vectors through an operator-declared alias; `models()` lists
the aliases with their `dimensions` and `maxInputBytes`. Pass `"query"`
or `"document"` as the purpose. An input over the limit is rejected, not
truncated, so size chunks from `maxInputBytes`."#;

const SESSION_GUIDANCE: &str = r#"Session state (`submilli:session`): a key-value store scoped to this
session — `set(key, value)` writes, `get<T>(key)` reads it back checked
against `T` (throws a catchable `TypeError` on a shape mismatch),
`has`/`remove`/`list` round it out. There is no `set<T>`; the value's
type is inferred. It lasts **until the session ends** and survives a
server restart. A key may still be missing, as in a new session, and
`get<T>(key)` returns `T | undefined`, so handle the `undefined`."#;

impl PromptSurface {
    fn discovery_tools(self) -> [&'static str; 3] {
        match self {
            Self::Mcp => [
                "submilli__typescript__packages__search",
                "submilli__typescript__packages__docs",
                "submilli__typescript__builtins__docs",
            ],
            Self::Rest => ["search", "docs", "builtins"],
        }
    }
}

const HTTP_GUIDANCE: &str = r#"When making outbound HTTP, do NOT construct `Authorization` headers
or include API keys in query strings. The operator's policy
configures an `auth_proxy` that injects credentials transparently —
just hit the URL. An HTTP 401/403 or "authentication required" response
means credentials are not configured for that host: do not hunt for
tokens or build auth headers — stop and report it."#;

fn stdlib_modules_phrase(scope: &DocsScope) -> String {
    [
        "submilli:code",
        "submilli:csv",
        "submilli:fs",
        "submilli:http",
        "submilli:ws",
        "submilli:url",
        "submilli:crypto",
        "submilli:uuid",
        "submilli:session",
        "submilli:llm",
        "submilli:embedding",
    ]
    .into_iter()
    .filter(|name| scope.allows(name))
    .map(|name| format!("`{name}`"))
    .collect::<Vec<_>>()
    .join(", ")
}

/// A worked example of using a *typed* MCP tool result directly — narrowing an
/// optional (`foo?`) field instead of casting. Targets the observed failure of
/// LLMs casting an already-typed result to a hand-written subset interface.
/// Lives apart from the format string so the braces and quotes stay readable.
const MCP_PACKAGES_EXAMPLE: &str = r#"  import github from "@mcp/github";
  // list_commits is already typed — no cast. `commit` is optional, so narrow
  // it against undefined before reading a field.
  function main(): string {
    const commits = github.list_commits({ owner: "o", repo: "r" });
    let last = "";
    for (const c of commits) {
      if (c.commit !== undefined) last = c.commit.message;
    }
    return last;
  }"#;

/// Resolve `{mcp_packages}`: empty when the blueprint declares no MCP servers,
/// else a short note explaining discovery of available `@mcp/<server>` packages and how to
/// consume their tools — use a typed result directly, cast only for `unknown`.
/// Injected only when relevant, so the no-MCP prompt stays terse.
fn mcp_packages_phrase(blueprint: &Blueprint) -> String {
    if blueprint.mcp.is_empty() {
        return String::new();
    }
    format!(
        "MCP servers are configured. Call `{{t_search}}` with `@mcp/` to find \
         currently available packages; unauthenticated or unreachable servers are omitted. \
         Call `{{t_docs}}` with an available package \
         name for its tools and signatures, then `import` it. Most tools are \
         typed — read the signature and use the result directly, narrowing \
         optional (`foo?`) fields against `undefined` before access; do not cast a \
         typed result to a hand-written type. Cast (`as T`) only when a tool's \
         return type is literally `unknown` (its server published no output \
         schema): make a test call to see the shape, then declare a type alias \
         or `interface` and cast. Using a typed result directly:\n\n{MCP_PACKAGES_EXAMPLE}"
    )
}

/// Resolve the `{builtins}` placeholder — the catalog of globals in scope
/// without an `import`, sourced from the prelude so it can't drift from the
/// compiler. Blueprint-independent.
fn builtins_phrase() -> String {
    let b = interpreter::packages::builtins();
    let types = b.types.join(", ");
    let Some((last, rest)) = b.namespaces.split_last() else {
        return types;
    };
    if rest.is_empty() {
        return format!("{types}, and the namespace {last}");
    }
    format!("{types}, and the namespaces {} and {last}", rest.join(", "))
}

/// Describe the bound blueprint's VFS configuration for the sandbox section.
fn vfs_mode_phrase(vfs: &submilli_blueprint::VfsConfig) -> String {
    use submilli_blueprint::VfsConfig;
    let size_limit_phrase = || -> String {
        vfs.size_limit()
            .map_or(String::new(), |bytes| format!(" (limit: {bytes} bytes)"))
    };
    let root = match vfs {
        VfsConfig::None => return "none — `submilli:fs` is disabled".into(),
        VfsConfig::Ephemeral { .. } => {
            format!(
                "ephemeral — a fresh sandbox, wiped after each call{}",
                size_limit_phrase()
            )
        }
        VfsConfig::PerSession { .. } => format!(
            "per_session — a sandbox that persists across calls in this session{}",
            size_limit_phrase()
        ),
        VfsConfig::Named { volume, access, .. } => format!(
            "named — volume `{volume}` ({}), whose files persist across calls and sessions and \
             are shared with other blueprints that use it",
            access_phrase(*access)
        ),
    };
    let mounts: Vec<String> = vfs
        .mounts()
        .iter()
        .map(|(path, mount)| {
            format!(
                "`{path}` → volume `{}` ({})",
                mount.volume,
                access_phrase(mount.access)
            )
        })
        .collect();
    if mounts.is_empty() {
        return root;
    }
    format!(
        "{root}; named volumes mounted at {} keep their files across sessions (see `fs.info()`)",
        mounts.join(", ")
    )
}

/// A blueprint that leaves `access` out takes whatever the server declares,
/// which the prompt cannot see.
fn access_phrase(access: Option<submilli_blueprint::Access>) -> &'static str {
    match access {
        Some(submilli_blueprint::Access::ReadOnly) => "read-only",
        Some(submilli_blueprint::Access::ReadWrite) => "read-write",
        None => "access set by the server",
    }
}

/// The host scope an HTTP operation is permitted against.
enum HostScope {
    /// Any host — an unfiltered `allow`, or one whose filter doesn't constrain
    /// `host` (or constrains it only with a `*` glob).
    Any,
    /// A specific, non-empty set of host patterns (exact, glob, or regex).
    Hosts(Vec<String>),
}

/// Resolve the `{http_access}` placeholder: a terse summary of which hosts the
/// `main` script may reach with each HTTP method, derived from the blueprint's
/// `allow` rules. A request an `ask-human` or `ask-admin` rule matches waits for
/// approval, and the server is deny-by-default, so only explicit `allow` rules
/// grant access outright — and a policy-free blueprint reaches nothing. Under `default: allow` the posture inverts: every method
/// reaches any host unless a `deny` rule carves it out, which is too varied to
/// summarize per-method, so we state the posture instead.
/// `http_visible` is whether the blueprint's programs see `submilli:http`. Only
/// the REST surface can ask an approver.
fn http_access_phrase(blueprint: &Blueprint, http_visible: bool, surface: PromptSurface) -> String {
    if blueprint.default_action == Some(DefaultAction::Allow) {
        return "any host, any method (allow-by-default; specific `deny` rules may \
                carve out hosts or methods)"
            .into();
    }
    let rules = blueprint.permissions.get(MAIN_CALLER);
    let mut groups: Vec<(Vec<String>, HostScope)> = Vec::new();
    for cap in http_capabilities() {
        let Some(scope) = allowed_host_scope(rules, cap) else {
            continue;
        };
        let label = if cap == "http.request" {
            request_label(rules)
        } else {
            method_label(cap)
        };
        match groups.iter_mut().find(|(_, s)| same_scope(s, &scope)) {
            Some((labels, _)) => labels.push(label),
            None => groups.push((vec![label], scope)),
        }
    }
    if groups.is_empty() && http_visible {
        return match surface {
            PromptSurface::Rest => {
                "only with approval: each request waits for its approver's decision".into()
            }
            PromptSurface::Mcp => {
                "none: requests need approval, which can't be asked for over MCP".into()
            }
        };
    }
    if groups.is_empty() {
        return "none — `submilli:http` is blocked by policy".into();
    }
    groups
        .iter()
        .map(|(labels, scope)| format!("{} → {}", labels.join(", "), render_scope(scope)))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The `http.*` capability names, in catalog order.
fn http_capabilities() -> impl Iterator<Item = &'static str> {
    capabilities::catalog()
        .iter()
        .filter(|g| g.module == HTTP_MODULE)
        .flat_map(|g| g.capabilities.iter().map(|c| c.name))
}

/// The host scope `allow`ed for `capability`, or `None` if no rule allows it.
/// Unions across rules: any unconstrained-host rule wins (`Any`); otherwise the
/// host patterns from every allowing rule are gathered.
fn allowed_host_scope(
    rules: Option<&Vec<submilli_blueprint::PermissionRule>>,
    capability: &str,
) -> Option<HostScope> {
    let allowing = rules?
        .iter()
        .filter(|r| r.capability == capability && r.action == Action::Allow);
    let mut hosts = Vec::new();
    let mut allowed = false;
    for rule in allowing {
        allowed = true;
        match rule_host_scope(rule.filter.as_ref()) {
            HostScope::Any => return Some(HostScope::Any),
            HostScope::Hosts(patterns) => {
                for p in patterns {
                    if !hosts.contains(&p) {
                        hosts.push(p);
                    }
                }
            }
        }
    }
    if !allowed {
        return None;
    }
    Some(HostScope::Hosts(hosts))
}

/// The host scope a single `allow` rule grants: `Any` when nothing pins the
/// host (no filter, a filter that doesn't mention `host`, or a `host glob "*"`),
/// otherwise the listed host patterns.
fn rule_host_scope(filter: Option<&FilterExpr>) -> HostScope {
    let Some(filter) = filter else {
        return HostScope::Any;
    };
    let matches = filter.field_matches("host");
    if matches.is_empty() || matches.iter().any(is_wildcard_glob) {
        return HostScope::Any;
    }
    HostScope::Hosts(matches.iter().map(render_match).collect())
}

fn is_wildcard_glob(m: &FieldMatch) -> bool {
    matches!(m, FieldMatch::Glob(p) if p == "*")
}

fn render_match(m: &FieldMatch) -> String {
    match m {
        FieldMatch::Equals(s) | FieldMatch::Glob(s) => s.clone(),
        FieldMatch::Regex(s) => format!("/{s}/"),
    }
}

fn render_scope(scope: &HostScope) -> String {
    match scope {
        HostScope::Any => "any host".into(),
        HostScope::Hosts(hosts) => hosts.join(", "),
    }
}

fn same_scope(a: &HostScope, b: &HostScope) -> bool {
    match (a, b) {
        (HostScope::Any, HostScope::Any) => true,
        (HostScope::Hosts(x), HostScope::Hosts(y)) => x == y,
        _ => false,
    }
}

/// `request`, with the methods its allowing rules pin when every one of them
/// requires `method == "<METHOD>"` at its top level: `request (GET, HEAD)`. A
/// lowercase method pins nothing, since the check reports methods uppercase.
fn request_label(rules: Option<&Vec<submilli_blueprint::PermissionRule>>) -> String {
    let allowing = rules
        .into_iter()
        .flatten()
        .filter(|r| r.capability == "http.request" && r.action == Action::Allow);
    let mut methods: Vec<&str> = Vec::new();
    for rule in allowing {
        let pinned = rule.filter.as_ref().and_then(|filter| {
            filter
                .conjuncts()
                .into_iter()
                .find_map(|term| term.equals_literal("method"))
                .filter(|method| *method == method.to_ascii_uppercase())
        });
        let Some(method) = pinned else {
            return "request".into();
        };
        if !methods.contains(&method) {
            methods.push(method);
        }
    }
    format!("request ({})", methods.join(", "))
}

/// `http.get` → `GET`; `http.download` keeps its verb-less name.
fn method_label(capability: &str) -> String {
    let verb = capability.strip_prefix("http.").unwrap_or(capability);
    match verb {
        "download" | "request" => verb.to_string(),
        other => other.to_uppercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use submilli_blueprint::VfsConfig;

    fn phrase(blueprint: &Blueprint) -> String {
        let http_visible = DocsScope::for_blueprint(blueprint, &[]).allows(HTTP_MODULE);
        http_access_phrase(blueprint, http_visible, PromptSurface::Rest)
    }

    #[test]
    fn a_request_grant_names_the_methods_it_pins() {
        let pinned = blueprint_with(
            "    - capability: http.request\n      filter: method == \"GET\"\n      action: allow\n",
        );
        assert_eq!(phrase(&pinned), "request (GET) → any host");
        let open = blueprint_with("    - capability: http.request\n      action: allow\n");
        assert_eq!(phrase(&open), "request → any host");
        // A method under `not` or `or` pins nothing.
        let negated = blueprint_with(
            "    - capability: http.request\n      filter: not method == \"DELETE\"\n      action: allow\n",
        );
        assert_eq!(phrase(&negated), "request → any host");
        let lowercase = blueprint_with(
            "    - capability: http.request\n      filter: method == \"get\"\n      action: allow\n",
        );
        assert_eq!(phrase(&lowercase), "request → any host");
    }

    #[test]
    fn discovery_names_match_each_prompt_surface() {
        for surface in [PromptSurface::Mcp, PromptSurface::Rest] {
            let rendered = execute_tool_description(&Blueprint::default(), surface);
            for name in surface.discovery_tools() {
                assert!(rendered.contains(&format!("`{name}`")), "{rendered}");
            }
            for stale in [
                "`packages.search`",
                "`packages.docs`",
                "`builtins.docs`",
                "{t_",
            ] {
                assert!(!rendered.contains(stale), "{rendered}");
            }
        }
    }

    /// Build a blueprint from `main`-caller rule lines (real parse path).
    fn blueprint_with(rule_lines: &str) -> Blueprint {
        let yaml = format!("name: t\npermissions:\n  main:\n{rule_lines}");
        submilli_blueprint::parse(&yaml).expect("valid blueprint")
    }

    #[test]
    fn template_strips_markers_and_resolves_placeholders() {
        let template = prompt_template();
        assert!(!template.is_empty());
        assert!(!template.starts_with("\n## The prompt"));

        let rendered = execute_tool_description(&Blueprint::default(), PromptSurface::Mcp);
        assert_rendered_cleanly(&rendered);
    }

    #[test]
    fn prompt_omits_hidden_libraries_and_their_guidance() {
        let denied = execute_tool_description(&Blueprint::default(), PromptSurface::Mcp);
        for hidden in [
            "submilli:http",
            "submilli:ws",
            "submilli:fs",
            "submilli:code",
            "When making outbound HTTP",
            "Sandbox: File system",
            "Network (",
        ] {
            assert!(!denied.contains(hidden), "{hidden}: {denied}");
        }
        assert_rendered_cleanly(&denied);
        for action in ["allow", "ask-human"] {
            let blueprint = blueprint_with(&format!(
                "    - capability: http.get\n      action: {action}\n"
            ));
            let rendered = execute_tool_description(&blueprint, PromptSurface::Mcp);
            assert!(rendered.contains("submilli:http"));
            assert!(rendered.contains("When making outbound HTTP"));
            assert!(!rendered.contains("submilli:fs"));
            assert!(!rendered.contains("submilli:code"));
            assert!(!rendered.contains("blocked by policy"));
        }
        for (capability, code_visible) in [("fs.mkdir", false), ("fs.read", true)] {
            let blueprint = blueprint_with(&format!(
                "    - capability: {capability}\n      action: allow\n"
            ));
            let rendered = execute_tool_description(&blueprint, PromptSurface::Mcp);
            assert!(rendered.contains("submilli:fs"));
            assert!(rendered.contains("Sandbox: File system ephemeral"));
            assert_eq!(rendered.contains("submilli:code"), code_visible);
            assert!(!rendered.contains("submilli:http"));
        }
    }

    #[test]
    fn llm_prompt_guidance_requires_configuration_and_permission() {
        let config = "llm:\n  providers:\n    test:\n      type: anthropic\n  models:\n    test-model:\n      provider: test\n";
        for (configuration, policy, visible) in [
            ("", "default: allow\n", false),
            (config, "", false),
            (config, "default: allow\n", true),
            (
                config,
                "permissions:\n  main:\n    - capability: llm.call\n      action: ask-human\n",
                true,
            ),
        ] {
            let blueprint =
                submilli_blueprint::parse(&format!("name: test\n{configuration}{policy}")).unwrap();
            let prompt = execute_tool_description(&blueprint, PromptSurface::Mcp);
            for text in [
                "submilli:llm",
                "Model calls",
                "text(model, prompt)",
                "call<T>",
                "contextWindow",
                "models()",
            ] {
                assert_eq!(prompt.contains(text), visible, "{text}: {prompt}");
            }
            assert!(!prompt.contains("{llm_guidance}"));
        }
    }

    #[test]
    fn embedding_prompt_guidance_requires_an_alias_and_permission() {
        let config = "embedding:\n  providers:\n    test:\n      type: huggingface\n      base_url: https://hf.example.com\n  models:\n    docs:\n      provider: test\n      model: bge\n      dimensions: 4\n";
        for (configuration, policy, visible) in [
            ("", "default: allow\n", false),
            (config, "", false),
            (config, "default: allow\n", true),
            (
                config,
                "permissions:\n  main:\n    - capability: embedding.embed\n      action: ask-human\n",
                true,
            ),
        ] {
            let blueprint =
                submilli_blueprint::parse(&format!("name: test\n{configuration}{policy}")).unwrap();
            let prompt = execute_tool_description(&blueprint, PromptSurface::Mcp);
            for text in ["submilli:embedding", "Embeddings (", "maxInputBytes"] {
                assert_eq!(prompt.contains(text), visible, "{text}: {prompt}");
            }
            assert!(!prompt.contains("{embedding_guidance}"));
        }
    }

    #[test]
    fn session_prompt_guidance_follows_any_session_operation() {
        let rule =
            |capability: &str| format!("    - capability: {capability}\n      action: allow\n");
        for (policy, visible) in [
            (String::new(), false),
            // Reading alone, or writing alone, is a usable subset.
            (
                format!("permissions:\n  main:\n{}", rule("session.read")),
                true,
            ),
            (
                format!("permissions:\n  main:\n{}", rule("session.write")),
                true,
            ),
            ("default: allow\n".into(), true),
            (
                format!(
                    "permissions:\n  main:\n{}{}",
                    rule("session.read"),
                    rule("session.write")
                ),
                true,
            ),
        ] {
            let blueprint = submilli_blueprint::parse(&format!("name: test\n{policy}")).unwrap();
            let prompt = execute_tool_description(&blueprint, PromptSurface::Mcp);
            for text in [
                "submilli:session",
                "Session state",
                "until the session ends",
            ] {
                assert_eq!(prompt.contains(text), visible, "{policy}: {text}: {prompt}");
            }
            assert!(!prompt.contains("{session_guidance}"));
        }
    }

    #[test]
    fn git_prompt_guidance_follows_configuration_not_capability_grants() {
        for config in [
            "",
            "git:\n  identity:\n    name: Agent\n    email: agent@example.com\n",
        ] {
            for policy in [
                "default: allow\n",
                "default: deny\n",
                "permissions:\n  main:\n    - capability: git.init\n      action: allow\n",
            ] {
                let blueprint =
                    submilli_blueprint::parse(&format!("name: test\n{config}{policy}")).unwrap();
                let prompt = execute_tool_description(&blueprint, PromptSurface::Mcp);
                for text in [
                    "submilli:git",
                    "Git is available",
                    "init, clone, fetch/pull, push",
                    "Force push is not supported",
                ] {
                    assert_eq!(
                        prompt.contains(text),
                        !config.is_empty(),
                        "{text}: {prompt}"
                    );
                }
                assert!(!prompt.contains("{git_package}"));
            }
        }
    }

    #[test]
    fn tools_guidance_needs_a_tools_call_grant_and_a_rest_caller() {
        let granted = submilli_blueprint::parse(
            "name: test\npermissions:\n  main:\n    - capability: tools.call\n      action: allow\n",
        )
        .unwrap();
        let rest = execute_tool_description(&granted, PromptSurface::Rest);
        assert!(rest.contains("`@tools` package"), "{rest}");
        assert!(rest.contains("Call `search` with `@tools`"), "{rest}");
        assert!(rest.contains("`TimeoutError`"));
        assert!(!execute_tool_description(&granted, PromptSurface::Mcp).contains("@tools"));
        let denied = submilli_blueprint::parse("name: test\ndefault: deny\n").unwrap();
        let rest = execute_tool_description(&denied, PromptSurface::Rest);
        assert!(!rest.contains("@tools"));
        assert!(!rest.contains("{tools_package}"));
    }

    #[test]
    fn approval_guidance_is_its_own_paragraph_on_rest_only() {
        let asks = blueprint_with("    - capability: http.get\n      action: ask-human\n");
        let rest = execute_tool_description(&asks, PromptSurface::Rest);
        assert!(
            rest.contains("\n\nSome calls under this blueprint need approval"),
            "{rest}"
        );
        let mcp = execute_tool_description(&asks, PromptSurface::Mcp);
        assert!(!mcp.contains("Some calls under this blueprint"), "{mcp}");
    }

    /// The template's placeholder names: `{name}` tokens, which code braces
    /// such as `{ page_index: page }` never match.
    fn template_placeholders() -> Vec<&'static str> {
        prompt_template()
            .split('{')
            .skip(1)
            .filter_map(|after| {
                let (name, _) = after.split_once('}')?;
                (!name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
                    .then_some(name)
            })
            .collect()
    }

    /// The rendered prompt has no blank-line run and no unresolved placeholder.
    fn assert_rendered_cleanly(rendered: &str) {
        assert!(!rendered.contains("\n\n\n"), "{rendered}");
        let placeholders = template_placeholders();
        // An empty scan would make every check below vacuous.
        assert!(placeholders.contains(&"llm_guidance"), "{placeholders:?}");
        for name in placeholders {
            let placeholder = format!("{{{name}}}");
            assert!(
                !rendered.contains(&placeholder),
                "{placeholder}: {rendered}"
            );
        }
    }

    /// Every conditional block at once: each is its own paragraph and nothing
    /// is left unresolved.
    #[test]
    fn every_conditional_block_renders_as_its_own_paragraph() {
        let yaml = r#"
name: t
llm:
  providers:
    test:
      type: anthropic
  models:
    m:
      provider: test
embedding:
  providers:
    test:
      type: huggingface
      base_url: https://hf.example.com
  models:
    docs:
      provider: test
      model: bge
      dimensions: 4
git:
  identity:
    name: Agent
    email: agent@example.com
mcp:
  linear:
    url: https://x/mcp
permissions:
  main:
    - capability: http.get
      action: ask-human
    - capability: fs.read
      action: allow
    - capability: session.read
      action: allow
    - capability: session.write
      action: allow
    - capability: llm.call
      action: allow
    - capability: embedding.embed
      action: allow
    - capability: tools.call
      action: allow
"#;
        let blueprint = submilli_blueprint::parse(yaml).expect("valid blueprint");
        let rendered = execute_tool_description(&blueprint, PromptSurface::Rest);
        assert_rendered_cleanly(&rendered);
        for paragraph in [
            "MCP servers are configured.",
            "The application may offer its own tools",
            "Git is available as `submilli:git`.",
            "Some calls under this blueprint need approval",
            "When making outbound HTTP",
            "Sandbox: File system",
            "Session state (`submilli:session`)",
            "Embeddings (`submilli:embedding`)",
            "Model calls (`submilli:llm`)",
            "Do the work in one program",
        ] {
            assert!(
                rendered.contains(&format!("\n\n{paragraph}")),
                "{paragraph}: {rendered}"
            );
        }
        assert!(
            rendered.contains(".\nNetwork (`submilli:http`)"),
            "{rendered}"
        );
    }

    /// Placeholders that resolve to nothing leave no blank-line runs, on either
    /// side of the one block that is present, or with none present.
    #[test]
    fn empty_placeholders_collapse_to_one_paragraph_break() {
        for (rule_lines, present) in [
            (
                "    - capability: session.read\n      action: allow\n",
                "\n\nSession state (`submilli:session`)",
            ),
            (
                "    - capability: http.get\n      action: allow\n",
                "\n\nNetwork (`submilli:http`)",
            ),
        ] {
            let blueprint = blueprint_with(rule_lines);
            for surface in [PromptSurface::Mcp, PromptSurface::Rest] {
                let rendered = execute_tool_description(&blueprint, surface);
                assert_rendered_cleanly(&rendered);
                assert!(rendered.contains(present), "{present}: {rendered}");
            }
        }
        for surface in [PromptSurface::Mcp, PromptSurface::Rest] {
            assert_rendered_cleanly(&execute_tool_description(&Blueprint::default(), surface));
        }
    }

    #[test]
    fn crlf_line_breaks_collapse_like_lf() {
        assert_eq!(collapse_blank_lines("a\r\n\r\n\r\n\r\nb\r\nc"), "a\n\nb\nc");
    }

    #[test]
    fn mcp_packages_absent_without_servers() {
        let rendered = execute_tool_description(&Blueprint::default(), PromptSurface::Mcp);
        assert!(mcp_packages_phrase(&Blueprint::default()).is_empty());
        assert!(!rendered.contains("MCP packages available"));
    }

    #[test]
    fn mcp_packages_require_discovery_before_importing() {
        let bp = submilli_blueprint::parse("name: t\nmcp:\n  linear:\n    url: https://x/mcp\n")
            .expect("valid blueprint");
        let rendered = execute_tool_description(&bp, PromptSurface::Mcp);
        assert!(rendered.contains("MCP servers are configured"));
        assert!(!mcp_packages_phrase(&bp).contains("@mcp/linear"));
        assert!(rendered.contains("unauthenticated or unreachable servers are omitted"));
        assert!(rendered.contains("return type is literally `unknown`"));
        assert!(rendered.contains("use the result directly"));
        assert!(!rendered.contains("raw `string`"));
        assert!(!rendered.contains("{mcp_packages}"));
    }

    #[test]
    fn vfs_mode_reflects_the_config() {
        let sess = Blueprint {
            vfs: VfsConfig::PerSession {
                size_limit: Some(1024),
                mounts: Default::default(),
                cwd: None,
            },
            ..Blueprint::default()
        };
        assert!(vfs_mode_phrase(&Blueprint::default().vfs).contains("ephemeral"));
        assert!(vfs_mode_phrase(&sess.vfs).contains("per_session"));
    }

    #[test]
    fn vfs_mode_names_named_roots_and_mounts() {
        let bp = submilli_blueprint::parse(
            "name: x\nvfs:\n  mode: named\n  volume: notes\n  access: read_only\n  mounts:\n    /memory: {mode: named, volume: memory}\n",
        )
        .unwrap();
        let phrase = vfs_mode_phrase(&bp.vfs);
        assert!(
            phrase.starts_with("named — volume `notes` (read-only)"),
            "{phrase}"
        );
        assert!(
            phrase.contains("`/memory` → volume `memory` (access set by the server)"),
            "{phrase}"
        );
    }

    #[test]
    fn no_http_rules_reads_as_blocked() {
        assert_eq!(
            phrase(&Blueprint::default()),
            "none — `submilli:http` is blocked by policy"
        );
        // Approval keeps discovery visible; a request runs once it is approved.
        let bp = blueprint_with("    - capability: http.get\n      action: ask-human\n");
        assert_eq!(
            phrase(&bp),
            "only with approval: each request waits for its approver's decision"
        );
        assert_eq!(
            http_access_phrase(&bp, true, PromptSurface::Mcp),
            "none: requests need approval, which can't be asked for over MCP"
        );
    }

    #[test]
    fn unfiltered_allow_is_any_host() {
        let bp = blueprint_with("    - capability: http.get\n      action: allow\n");
        assert_eq!(phrase(&bp), "GET → any host");
    }

    #[test]
    fn wildcard_glob_and_host_free_filter_are_any_host() {
        let star = blueprint_with(
            "    - capability: http.get\n      filter: host glob \"*\"\n      action: allow\n",
        );
        assert_eq!(phrase(&star), "GET → any host");
        // a filter that constrains only the body size leaves the host unbounded
        let body_size_only = blueprint_with(
            "    - capability: http.post\n      filter: body_size < 1000\n      action: allow\n",
        );
        assert_eq!(phrase(&body_size_only), "POST → any host");
    }

    #[test]
    fn specific_hosts_are_listed_and_methods_grouped_by_scope() {
        let allow_host = |cap: &str, host: &str| {
            format!(
                "    - capability: {cap}\n      filter: host == \"{host}\"\n      action: allow\n"
            )
        };
        let rules = format!(
            "{}{}    - capability: http.download\n      filter: host glob \"cdn.example.com\"\n      action: allow\n",
            allow_host("http.get", "api.example.com"),
            allow_host("http.post", "api.example.com"),
        );
        let bp = blueprint_with(&rules);
        assert_eq!(
            phrase(&bp),
            "GET, POST → api.example.com; download → cdn.example.com"
        );
    }
}
