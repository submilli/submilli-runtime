---
title: "Resources reference"
description: "YAML resources for Submilli Agents, including document structure, roles, examples, fields, and validation rules."
slug: agents/reference/resources
docType: reference
product: agents
sidebar:
  label: "Resources"
  order: 11
---

Workspace configuration in Submilli Agents lives in YAML documents under `apiVersion: agents.submilli.ai/v1`. Applying a changed document writes an immutable revision. Applying a document identical to the active revision returns `changed: false` without creating another revision. The parser rejects unknown keys in `metadata` and `spec`, except under `Agent.spec.permissions` where attached Package names act as caller keys.

## Document envelope and quantities

```yaml
apiVersion: agents.submilli.ai/v1
kind: <ResourceKind>
metadata:
  name: <resource-name>
  space: <space-name> # Required for InSpace kinds, forbidden for Global kinds
spec: {}
status:
  revision: "0"       # Optional on apply: "0" requires absence, or exact active revision for conditional edits
```

- Multi-document streams separate YAML mapping documents with `---` and enforce strict YAML 1.2 booleans.
- On read, `status` carries server-maintained fields such as `revision`, `validity` (`valid` or `invalid` with `reason`), `session_secrets`, `managed_by` (`operator` or `system`), `commit`, `content_hash`, `memories`, `skill_repository`, Skill metadata, or Function status (`state`, `runtime_version`, `requires`, `statistics`). On apply, only `status.revision` is read.

### Apply and dry-run response shapes

`POST /v1/documents` returns a `DocumentOutcome[]` array (one outcome per submitted document, in order). `POST /v1/documents?dry_run=true` returns `{ "outcomes": [...], "agents"?: [...], "permission_findings"?: [...] }`, omitting `agents` and `permission_findings` whenever those arrays are empty.

```json title="Successful change, unchanged apply, and rejected document"
[
  {
    "applied": {
      "resource": "Agent pied-piper/billing-helper",
      "revision": "5",
      "changed": true,
      "validity": { "state": "valid" }
    }
  },
  {
    "applied": {
      "resource": "Space pied-piper",
      "revision": "4",
      "changed": false
    }
  },
  {
    "rejected": {
      "code": "changed_since_read",
      "message": "expected revision 3, active revision is 4"
    }
  }
]
```

```json title="Empty dry-run response (optional empty arrays omitted)"
{
  "outcomes": []
}
```

| Quantity | Format | Examples |
| --- | --- | --- |
| Duration | `<u64>(ms\|s\|m\|h)` with a positive integer and explicit unit | `500ms`, `30s`, `2h` |
| Byte | `<u64>` with optional decimal (`K`, `M`, `G`, `T`) or binary (`Ki`, `Mi`, `Gi`, `Ti`) suffix | `256Mi`, `10Gi` |
| Count | Positive integer or string with `K`, `M`, `B`, or `T` suffix | `1B`, `1000000` |

## Resource kinds

Global resources belong to the workspace. `InSpace` resources require a Space name. The `Cluster` resource describes the workspace.

| Kind | Placement | REST path segment | Operator-declarable | Space-grantable |
| --- | --- | --- | --- | --- |
| `Cluster` | Global | `clusters` | Yes (`name: cluster`) | No |
| `Space` | Global | `spaces` | Yes | No |
| `OAuthProvider` | Global | `oauth-providers` | Yes | `grants.oauth_providers` |
| `ModelProvider` | Global | `model-providers` | Yes | No |
| `Model` | Global | `models` | Yes | `grants.models` |
| `EmbeddingProvider` | Global | `embedding-providers` | Yes | No |
| `EmbeddingModel` | Global | `embedding-models` | Yes | `grants.embedding_models` |
| `Webhook` | Global | `webhooks` | No | `grants.webhooks` |
| `Package` | Global | `packages` | Yes | `grants.packages` |
| `McpServer` | Global | `mcp-servers` | Yes | `grants.mcp_servers` |
| `SkillRepository` | Global | `skill-repositories` | Yes | `grants.skill_repositories` |
| `GlobalSecret` | Global | `global-secrets` | Yes (`env` or `file` only) | `grants.secrets` |
| `GlobalVolume` | Global | `global-volumes` | Yes (`host_path` only) | `grants.volumes` |
| `ClusterRoleBinding` | Global | `cluster-role-bindings` | Yes | No |
| `User` | Global | `users` | Yes | No |
| `Group` | Global | `groups` | Yes | No |
| `SpaceProfile` | InSpace | `space-profiles` | Yes (`name: profile`) | N/A |
| `Agent` | InSpace | `agents` | No | N/A |
| `Channel` | InSpace | `channels` | No | N/A |
| `Trigger` | InSpace | `triggers` | No | N/A |
| `ServiceAccount` | InSpace | `service-accounts` | No | N/A |
| `SpaceRoleBinding` | InSpace | `space-role-bindings` | Yes | N/A |
| `Secret` | InSpace | `secrets` | No | N/A |
| `Volume` | InSpace | `volumes` | Yes (`host_path` only) | N/A |
| `Memory` | InSpace | `memories` | No | N/A |
| `Skill` | InSpace | `skills` | Yes | N/A |
| `Function` | InSpace | `functions` | Yes | N/A |

Two related types are not catalog resource kinds:

- `Proposal` is a Space-scoped operational record created by learners and managed via `/v1/spaces/{space}/proposals` or Workspace MCP, not applied as YAML.
- `Patch` (`kind: Patch`) is an operator-config-only startup patch document targeting `Space`, `Agent`, or `Channel`, not accepted by `POST /v1/documents`.

## Roles

Workspace roles use `ClusterRoleBinding`. Space roles use `SpaceRoleBinding` and apply to the named Space.

| Role | YAML `spec.role` | Access |
| --- | --- | --- |
| Workspace admin | `admin` | Manage global resources and Space role bindings. |
| Workspace read only | `read_only` | Read global resources. |
| Space admin | `admin` | Manage Space resources, inspect transcripts, and decide Proposals and approvals. |
| Space user | `user` | Run agents, read Space resources and session metadata, and read own transcripts. |
| Approver | `approver` | Review and decide approvals. |
| External controller | `external_controller` | Open and control the caller’s own [External Channel sessions](/docs/agents/embedded-pi/) on the named Channel. |
| Space improver | `space_improver` | Read sessions and transcripts across the Space. |
| Session assessor | `session_assessor` | Record assessments. |
| Trigger runner | `trigger_runner` | Start API triggers. |
| Console user | `console_user` | Chat in the Console and read own sessions. |
| Assistant user | `assistant_user` | Use assistant chat and read own sessions. |

## Space-scoped resources

These documents define a scheduled agent. They assume the `pied-piper` Space grants the `billing-model` Model and the `billing-runner` ServiceAccount can open sessions.

```yaml
apiVersion: agents.submilli.ai/v1
kind: Agent
metadata:
  space: pied-piper
  name: billing-scanner
spec:
  type: autonomous
  model: billing-model
  instructions: Calculate the net invoice amount from the supplied charges and credits.
  permissions:
    default: deny
  root:
    ephemeral:
      size: 16Mi
---
apiVersion: agents.submilli.ai/v1
kind: Trigger
metadata:
  space: pied-piper
  name: morning-billing-scan
spec:
  service_account: billing-runner
  schedule:
    cron: "0 8 * * 1-5"
    time_zone: America/Los_Angeles
  run:
    agent: billing-scanner
    prompt: Calculate the net amount for charges of $420 and $185 with a $75 credit.
```

### `Agent`

| Field | Required | Type and rules |
| --- | --- | --- |
| `spec.type` | No | `"chat"` (default), `"autonomous"`, `"external"` or `"learner"`. External agents omit `model` and `model_settings`. |
| `spec.subject` | Conditional | Required when `type: learner`, forbidden otherwise. Either `{ agent: "<name>" }` or `{ space: true }`. Immutable after creation. |
| `spec.learning` | No | `"enabled"` or `"disabled"` (`chat`, `autonomous` and `external`, forbidden on `learner`). When omitted, the server tries to create a missing companion learner. See [provisioning limits](/docs/agents/learning/#learners-and-researchers). |
| `spec.model` | No | Granted `Model` name. Omit for external agents, which have no conversation model. Other agents use the installation default model list when omitted. |
| `spec.instructions` | Yes | Prompt text, may interpolate `${vars.NAME}`. |
| `spec.goal` | No | Hidden from the acting agent, read by learners and evaluators. |
| `spec.variables` | No | Map of variable name to `{ required?: bool, identity?: bool, default?: string }`. At most one `identity: true` variable, which implies required and forbids `default`. |
| `spec.tools` | No | Optional list from `read_space_documents`, `read_space_sessions`, `read_space_webhooks`. |
| `spec.packages` | No | List of Space-granted `Package` names. |
| `spec.skills` | No | List of Space-local `Skill` names. |
| `spec.functions` | No | List of Space-local `Function` names (no wildcards). |
| `spec.memories` | No | Map of Space `Memory` name to `{ access: "read" \| "remember" \| "write" }`. `write` requires the agent to be that Memory's `curator`. |
| `spec.mcp` | No | Map of alias (`[A-Za-z0-9_-]+`, imported as `@mcp/<alias>`) to `{ server: string, credentials?: Record<slot, AgentSecretName>, connection?: { binding: "per_user" \| "per_session" } \| { secret: string } \| { global_secret: string } }`. `credentials` and `connection` are mutually exclusive. |
| `spec.secrets` | No | Map of agent secret name to `{ global_secret: string }`, `{ secret: string }`, or `{ oauth: { provider, scopes?, binding: "per_user" \| "per_session" } }`. |
| `spec.permissions` | Yes | `{ default?: "deny" \| "allow", main?: Rule[], "<@scope/pkg>"?: Rule[] }`. If omitted, `default` is `deny`. Each rule has `{ name?, capability, filter?, action: "allow" \| "deny" \| "ask-human" \| "ask-admin" }`. |
| `spec.auth_proxy` | No | List of `{ host, auth?: { bearer: string } \| { basic: { username, password } }, headers?: Record<string, string>, query?: Record<string, string> }`. Applies to `main` HTTPS requests only, exact lowercase host match. |
| `spec.git` | No | `{ identity: { name, email }, username? }`. Supports `${vars.NAME}`. Private remotes use a declared `GIT_TOKEN` secret. |
| `spec.llm_models` | No | Granted `Model` names callable through `submilli:llm`. |
| `spec.embedding_models` | No | Granted `EmbeddingModel` names callable through `submilli:embedding`. |
| `spec.model_settings` | No | `{ max_output_tokens?: u64 }`. Omit for external agents. |
| `spec.execution` | No | `{ approval_timeout?, max_duration?, max_memory?, max_fuel?, max_output?, max_llm_tokens? }`. Defaults: `approval_timeout` `86400s` (server default), `max_duration` `30s`, `max_memory` `256Mi`, `max_fuel` `1B`, `max_output` `1Mi`, `max_llm_tokens` `1M`. `max_duration` and `max_output` also accept `"unlimited"`. |
| `spec.limits` | No | `{ max_session_state_bytes?, max_total_tokens?, max_model_calls_per_turn? }`. Defaults: 16 MiB state, no total token cap, 20 model calls per turn (accepts `"unlimited"`). |
| `spec.root` | Yes | One-key map: `{ ephemeral: { size } }`, `{ per_session: { size } }`, or `{ volume: MountSpec }`. |
| `spec.mounts` | No | Map of guest absolute path (under `/`) to `{ volume: { volume: string } \| { global_volume: string }, sub_path?, access: "read_only" \| "read_write" }`. |

### `Channel`

`spec` is a one-key map holding `console`, `use_chat`, `external` or `slack`.

| Key | Fields |
| --- | --- |
| `console` | `{ agent: string, instructions?: string }` |
| `external` | `{ agent: string, instructions?: string, inputs: { <name>: { schema, function?: string } } }`. Each input uses JSON Schema 2020-12 with local references. A bound Function must be on trial or active and listed by the external Agent. |
| `use_chat` | `{ agent: string, allowed_origins?: string[] }` |
| `slack` | `{ enabled?: bool, service_account, app_token, bot_token, reactions?: { pass?, fail? }, channels?: { agent, instructions?, allowed_channels?, listen_channels? }, direct_messages?: { agent, instructions?, allowed_users?, principal?: "service_account" \| "user", on_unmatched_user?: "service_account" \| "deny" } }`. At least one of `channels` or `direct_messages` must be set. |

### `Trigger`

| Field | Required | Type and rules |
| --- | --- | --- |
| `spec.disabled` | No | Boolean, default `false`. |
| `spec.service_account` | Yes | Same-Space `ServiceAccount` name with session-open permission. |
| `spec.instructions` | No | Literal session instructions. |
| `spec.schedule` | One source | `{ cron: string, time_zone?: string, missed?: "skip" \| "once" \| "all", concurrency?: "allow" \| "forbid" }`. |
| `spec.webhook` | One source | `{ name: string, events: [{ type: string }] }` referencing a granted global `Webhook`. |
| `spec.api` | One source | `{ inputs?: string[], concurrency?: "allow" \| "forbid", callback?: { url: string, signing_secret: string } }`. The server accepts and stores `callback`. Delivery is planned. Poll for results. |
| `spec.run` | Yes | `{ agent: string, prompt: string, function?: string, variables?: Record<string, string> }`. |

### `Function`

| Field | Required | Rules |
| --- | --- | --- |
| `metadata.name` | Yes | Lowercase kebab-case (`^[a-z][a-z0-9]*(-[a-z0-9]+)*$`), up to 64 ASCII bytes. |
| `spec.description` | Yes | Single non-empty paragraph up to 2,048 UTF-8 bytes, no blank lines. |
| `spec.source` | Yes | Synchronous Submilli TypeScript defining `export function run(...)`. Parameter and return types come from TypeScript directly (there are no YAML `parameters` or `result` schema fields). |
| `spec.evidence` | No | List of distinct `{ session: string, sequence: u64 }` references (`sequence >= 1`) or `{ session: string, external_execution: u64 }` citations for verified external executions. |
| `spec.external_tools` | No | Required tool contracts, each with `name`, `input_schema`, optional `output_schema` and optional `contract_version`. Omit tool descriptions. Changes to source or required contracts restart trial. |

### `Memory`

| Field | Required | Rules |
| --- | --- | --- |
| `spec.description` | Yes | Single non-empty line up to 200 bytes. |
| `spec.instructions` | No | Guidance up to 4 KiB. |
| `spec.curator` | No | Space agent allowed `access: write` on this Memory. |

### `Skill`

| Field | Required | Rules |
| --- | --- | --- |
| `metadata.name` | Yes | 1 to 64 lowercase ASCII letters, digits, or single hyphens. |
| `spec.source` | Yes | One-key map. Either `{ inline: { files: Record<RelativePath, string> } }` (must contain `SKILL.md` with frontmatter `name` and `description`, up to 1 MiB total) or `{ skill_repository: { name, skill } }` referencing a Space-granted `SkillRepository`. |

### `Secret` and `GlobalSecret`

`spec.type` (required) controls placement, bindability, and content:

| `spec.type` | Placement | Bindable on `Agent.spec.secrets` | Grantable to Space | Required content field |
| --- | --- | --- | --- | --- |
| `opaque` | Global or InSpace | Yes | Yes | `value`, `value_set: true`, `session: {}`, or operator-only global `env` / `file` |
| `oauth_secret` | Global or InSpace | Yes | Yes | `oauth: { provider, scopes? }` |
| `mcp_oauth_secret` | Global or InSpace | No (`Agent.spec.mcp` `connection` only) | Yes | `mcp_oauth: { server }` |
| `oauth_client_secret` | Global only | No | No | `value`, `value_set: true`, or operator `env` / `file` |
| `webhook_signing_secret` | Global only | No | No | `value`, `value_set: true`, or operator `env` / `file` |
| `callback_signing_secret` | InSpace only | No | N/A | `value` or `value_set: true` |
| `slack_app_token` | InSpace only | No | N/A | `value` or `value_set: true` |
| `slack_bot_token` | InSpace only | Yes | N/A | `value` or `value_set: true` |

### `Volume` and `GlobalVolume`

| Field | Required | Rules |
| --- | --- | --- |
| `spec.storage` | Yes | `"managed"` or operator-only `{ host_path: "/abs/path" }`. |
| `spec.access` | Yes | `"read_only"` or `"read_write"`. |
| `spec.size_limit` | No | Byte quantity enforced across the mounted directory. |
| `spec.instructions` | No | Text appended to prompts of agents mounting the Volume. |

### `SpaceProfile`, `ServiceAccount`, and `SpaceRoleBinding`

| Kind | Rules |
| --- | --- |
| `SpaceProfile` | Singleton per Space (`metadata.name: profile`), `spec: { description?: string, goal?: string }`. |
| `ServiceAccount` | `spec: {}` (for `sma_` API tokens) or `spec: { subject: { provider: string, value: string } }` (OIDC workload identity). |
| `SpaceRoleBinding` | One subject key (`user`, `group`, or `service_account`) plus `role` set to `admin`, `user`, `approver`, `space_improver`, `session_assessor`, `trigger_runner`, `console_user`, `assistant_user` or `external_controller`. The last requires `spec.channel` naming one External Channel. |

## Global resources

### `Space`, `Cluster`, `User`, `Group`, and `ClusterRoleBinding`

| Kind | Rules |
| --- | --- |
| `Cluster` | Singleton (`metadata.name: cluster`), `spec: { description?: string }`. |
| `Space` | `spec.grants` holds optional arrays `skill_repositories`, `webhooks`, `packages`, `mcp_servers`, `models`, `embedding_models`, `secrets`, `oauth_providers`, and map `volumes: Record<GlobalVolumeName, "read_only" \| "read_write">`. |
| `User` | `metadata.name` (OIDC user ID), `spec.email` (required valid email), optional `spec.display_name`. |
| `Group` | `spec: { members: [{ user: string }] }` (or built-in `metadata.name: all_users` with `spec: { all_users: true }`). |
| `ClusterRoleBinding` | Either `spec.user` or `spec.group`, plus `spec.role` (`admin` or `read_only`). |

### `ModelProvider`, `Model`, `EmbeddingProvider`, and `EmbeddingModel`

| Kind | Rules |
| --- | --- |
| `ModelProvider` | `spec.type` (`anthropic`, `google`, `openai`, `xai`, `openai_compatible`, `bedrock`), `spec.endpoint` (required for `openai_compatible` and `bedrock`), `spec.authentication` (`none` or `{ secret: "<GlobalSecret>" }`), optional `spec.supports_structured_outputs` (default `true`). |
| `Model` | `spec.provider`, `spec.provider_model`, `spec.context_window` (`u64`), `spec.max_output_tokens` (`u64`), optional `description`, `effort` (`low`, `medium`, `high`, `xhigh`, `max`), and `pricing: { currency?: "USD", input, output, cache_read?, cache_write? }` (USD per million tokens as decimal strings). |
| `EmbeddingProvider` | `spec.type` (`voyage`, `openai`, `google`, `jina`, `huggingface`), `spec.endpoint` (required for `huggingface`), `spec.authentication` (`none` or `{ secret: "<GlobalSecret>" }`). |
| `EmbeddingModel` | `spec.provider`, `spec.provider_model`, `spec.dimensions` (`u16`), optional `max_input_tokens`, `description`, `prompts: { query?, document? }` (`huggingface` only), and `pricing: { currency?: "USD", input }`. |

### `Package`, `McpServer`, `SkillRepository`, `OAuthProvider`, and `Webhook`

| Kind | Rules |
| --- | --- |
| `Package` | `metadata.name` is `"@scope/name"`, `spec.source` is `{ organization, repository, ref? }` (or operator-declared `{ builtin: { name } }`), and optional `spec.settings: Record<string, string>` provides compile-time values for `src/config.ts`. |
| `McpServer` | `spec.endpoint` (Streamable HTTP URL) and `spec.authentication` tagged by `type` (`none`, `bearer` with no extra fields because agents bind `credentials.token`, `headers` with nested `headers: Record<string, string>` using `${credentials.<slot>}` templates and rejecting protocol headers, or `oauth` with `issuer`, `resource`, `authorization_endpoint`, `token_endpoint`, optional `scopes`, `client_auth`, plus either `client_id` + optional `client_secret` or `dynamic_registration: true` + `registration_endpoint`). Discovery times out after 10 seconds and calls after 60 seconds. The discovery limit is 4,096 tools. |
| `SkillRepository` | `spec.github: { repository: "owner/repo" }` plus either `spec.commit` (full SHA) or `spec.tag` (existing tag only). |
| `OAuthProvider` | `spec.preset` (`slack`, `linear`, `github`, `notion`, `google`, `custom`), optional `default_scopes`, `client_id`, `client_secret` (`GlobalSecret` of type `oauth_client_secret`), `dynamic_registration`, `authorization_endpoint`, `token_endpoint`, `registration_endpoint`, `pkce`, `client_auth`, `authorization_params`, `scope_parameter`, `scope_separator`, `token_request_encoding` (`form` or `json`), `token_response_field`, `assumed_lifetime_seconds` (`61` to `604800`), and `token_target` (`user` or `bot` for Slack). |
| `Webhook` | Optional `spec.endpoint_id` (UUID, server-generated if omitted) plus either `spec.linear: { signing_secret }` or `spec.google_pubsub: { subscription, service_account_email, audience?, event_type_attribute?, concurrency_key_attribute? }`. |
