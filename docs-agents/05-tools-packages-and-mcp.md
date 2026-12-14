---
title: "Tools, Packages, and outbound MCP"
description: "Grant and attach GitHub Packages, outbound Streamable HTTP MCP servers, Volumes, sealed Secrets, and auth_proxy rules to a Submilli Agent."
slug: agents/tools-and-mcp
docType: how-to
product: agents
sidebar:
  label: "Tools and outbound MCP"
  order: 5
---

Under `permissions.default: deny` with no allow rules, `main` cannot call outbound network hosts (`submilli:http`, `submilli:ws`), outbound MCP servers, or gated operations inside Packages. Attached top-level Packages listed under `Agent.spec.packages` remain importable by `main`, while each gated operation inside an imported Package checks the caller's rules at runtime and throws `PermissionDeniedError` unless allowed.

When evaluating `main`, the runtime combines generated session grants with your explicit rules in a fixed order (first match wins):

1. **Prepended before your `main` rules:** Configured Memory grants (`submilli/memory.read`, `submilli/memory.remember`, and `submilli/memory.manage` scoped to each named memory, followed by fallback denies for those three Capabilities so author rules cannot widen Memory access; `@submilli/memory` receives its own scoped `fs.*`, `git.*`, and `variables.get` grants) plus enabled agent or learner tools (`tools.call` scoped to each enabled tool name).
2. **Your explicit `main` rules**, evaluated top to bottom.
3. **Appended after your `main` rules (so an earlier explicit `deny` rule can block or narrow them):** Attached Skills (`skill.load` scoped to each pinned Skill), human questions (`human.ask` from `submilli:human`), and session attachment reads (`fs.read`, `fs.stat`, `fs.list` scoped to `/attachments` when files are attached to the session).
4. **`permissions.default`** (`deny` or `allow`) if no rule matched.

Note the split between **module availability** (the compiler exposes a stdlib module whenever `main`'s rules could grant at least one of its Capabilities, while attached top-level Packages are always importable) and **per-call authorization** (the runtime checks every gated operation against those ordered rules and argument filters).

To call internal billing services, read shared Volumes, or query external SaaS tools, you attach Packages, outbound MCP servers, Volumes, and sealed Secrets.

Resources follow a two-step authority chain. A workspace admin registers shared global resources (`Package`, `McpServer`, `GlobalVolume`, `GlobalSecret`, `OAuthProvider`) and lists approved names in `Space.spec.grants`. A space admin then attaches a subset of those granted items on an `Agent` and writes permission rules for them.

Before starting, confirm that you have:

- Workspace admin rights (or an admin who has already declared and granted the Package, `McpServer`, or `OAuthProvider` to your Space).
- Space admin rights to edit your `Agent`, `Secret`, and `Volume` resources.

## Use your coding agent

If your coding agent or terminal is connected over [Workspace MCP](/docs/agents/workspace-mcp/) with `resources:apply`, open a prefilled prompt to wire a Package, outbound MCP server, Volume, or `auth_proxy` rule safely with a dry run first.

```text agent-prompt
Read https://submilli.ai/docs/agents/tools-and-mcp/ and
https://submilli.ai/docs/agents/reference/resources/ as the source.

Ask me for my space name, agent name, and which Capability I want to attach
(a granted Package, an outbound McpServer under spec.mcp, a Volume mount, or
an auth_proxy rule with a Secret). Do not invent names or ask me to paste raw
secret values.

Call list_resources with granted_to for my space to see what is already
granted, and call list_capabilities to inspect available Capability names and
filter fields. Draft the updated YAML, run dry_run_resources, and show me the
dry-run outcomes and permission findings before asking to apply.
```

After applying your changes, run [Verify attached Capabilities](#verify-attached-capabilities).

## Attach a Package

A `Package` wraps an API or domain workflow in typed, reviewed TypeScript compiled from a pinned GitHub commit. Workspace admins register a Package once at cluster scope and grant it to chosen Spaces:

```yaml
apiVersion: agents.submilli.ai/v1
kind: Package
metadata:
  name: "@pied-piper/billing"
spec:
  source:
    organization: pied-piper
    repository: billing-package
    ref: v1.2.0
  settings:
    baseUrl: "https://billing.pied-piper.example"
```

When applied, the node resolves `ref` to an immutable 40-character Git commit SHA in `status.commit` and validates `spec.settings` against the Package's `src/config.ts`. Re-applying an unchanged `source` keeps that pinned commit until `source` changes. (To build your own Package from scratch, follow the [Runtime Packages guide](/docs/runtime/packages/start-a-project/).)

Next, the workspace admin fetches the current `Space` document (`get_resource` over Workspace MCP or `GET /v1/spaces/pied-piper`), preserves its existing `spec.grants` (including granted `models`) and `status.revision`, and appends `"@pied-piper/billing"` to `spec.grants.packages`. Omitted grant collections default to empty when applying a `Space`, so applying a partial `Space` without existing grants would revoke models and invalidate agents in that Space:

```yaml
apiVersion: agents.submilli.ai/v1
kind: Space
metadata:
  name: pied-piper
status:
  revision: "4"
spec:
  grants:
    models:
      - claude-sonnet
    packages:
      - "@pied-piper/billing"
```

Preview the updated `Space` with Console **Review**, Workspace MCP `dry_run_resources`, or `POST /v1/documents?dry_run=true` before applying. Confirm that `outcomes` has no `rejected` entries, `outcomes[].applied.validity` (when present) is `valid`, and `agents[].after` does not turn any existing agent `invalid`.

Before creating the `Agent` below, create the `billing-api-key` Space `Secret` shown in [Wire sealed Secrets, OAuth, and `auth_proxy`](#wire-sealed-secrets-oauth-and-auth_proxy) (for sandbox testing, a placeholder value works if your mock Package targets a test endpoint), and plan to bind a Console `Channel` to `billing-accounts` before running the verification step at the end of this page.

Finally, the space admin attaches `@pied-piper/billing` on a dedicated `Agent` (named `billing-accounts` here so adding a required `customerId` variable does not break the earlier `billing-helper` Slack channel, because Slack rejects required variables other than `email` unless they have a default) and grants `main` permission to call its Capabilities (plus any `http.*` or `secrets.get` rules the Package itself requires under its own caller key):

```yaml
apiVersion: agents.submilli.ai/v1
kind: Agent
metadata:
  space: pied-piper
  name: billing-accounts
spec:
  model: claude-sonnet
  instructions: Help Pied Piper staff inspect charges for ${vars.customerId}.
  variables:
    customerId: { required: true }
  packages:
    - "@pied-piper/billing"
  secrets:
    BILLING_API_KEY: { secret: billing-api-key }
  permissions:
    default: deny
    main:
      - capability: pied-piper.com/charges.list
        filter: 'customerId == ${vars.customerId}'
        action: allow
    "@pied-piper/billing":
      - capability: http.get
        filter: 'host == "billing.pied-piper.example"'
        action: allow
      - capability: secrets.get
        filter: 'name == "BILLING_API_KEY"'
        action: allow
  root:
    ephemeral: { size: 1Gi }
```

Inside the sandbox, Submilli TypeScript runs synchronously with strict types. Agent code imports functions from `@pied-piper/billing` and calls them directly without `async`, `await`, or `Promise`:

```ts
import { listCharges, type Charge } from "@pied-piper/billing";

function main(): Charge[] {
  return listCharges({ customerId: "pied_piper" });
}
```

Only top-level Packages listed on the `Agent` are importable by `main` (and remain importable under `permissions.default: deny`, with their exported `check()` calls enforcing permission rules when invoked). Transitive Package dependencies provide types only.

## Connect an outbound MCP server

Use `kind: McpServer` to expose external Streamable HTTP MCP tools to `main` as a virtual Package named `@mcp/<alias>`. Outbound MCP supports Streamable HTTP tools only. `stdio` servers, MCP resources, prompts, sampling, and elicitation are not supported, and Packages cannot import `@mcp/*`.

First, a workspace admin creates the global `McpServer` (`spec.endpoint` and `spec.authentication` set to `none`, `bearer`, `headers`, or `oauth`) and adds its name to `Space.spec.grants.mcp_servers`:

```yaml
apiVersion: agents.submilli.ai/v1
kind: McpServer
metadata:
  name: linear-mcp
spec:
  endpoint: https://mcp.linear.app/mcp
  authentication:
    type: headers
    headers:
      Authorization: "${credentials.token}"
```

For `type: oauth`, workspace admins can call `POST /v1/mcp-servers/discover-oauth` with `{ "endpoint": "..." }` to discover protected-resource and authorization-server endpoints before writing the `McpServer` document.

Second, create the Space `Secret` named `linear-api-token` (or swap in an existing opaque Space secret name), then bind the granted server under `Agent.spec.mcp.<alias>` and add `mcp.<alias>` permission rules for `main`. The filter context exposes `tool` (the MCP tool name) and `transport` (`"streamable_http"`):

```yaml title="Agent (fragment)"
spec:
  secrets:
    LINEAR_TOKEN: { secret: linear-api-token }
  mcp:
    linear:
      server: linear-mcp
      credentials:
        token: LINEAR_TOKEN
  permissions:
    default: deny
    main:
      - capability: mcp.linear
        filter: 'tool == "list_issues" or tool == "get_issue"'
        action: allow
```

For OAuth-backed MCP servers, swap `credentials` for `connection`. Valid connection forms are `{ binding: per_user }` (which requires an `identity: true` variable on the agent), `{ binding: per_session }`, `{ secret: <space-mcp-oauth-secret> }`, or `{ global_secret: <global-mcp-oauth-secret> }`. Shared MCP OAuth secrets use `spec.type: mcp_oauth_secret` and bind only to `Agent.spec.mcp.<alias>.connection`.

Agent code imports allowed tools synchronously from `@mcp/linear`:

```ts
import { list_issues } from "@mcp/linear";

function main(): unknown {
  return list_issues({ team: "Billing" });
}
```

The runtime discovers tools live per request (10-second discovery timeout, 60-second tool call timeout, max 4,096 tools) and hides any server or tool that `main`'s rules can never allow.

## Mount Volumes and set filesystem rules

Each `Agent` requires `spec.root` set to `{ ephemeral: { size } }` (wiped after each program run), `{ per_session: { size } }` (kept for the life of one session), or `{ volume: ... }` (backed by a persistent Volume). To share files across sessions or mount read-only reference files, declare a space `Volume` (or a granted `GlobalVolume`) and mount it under `spec.mounts`:

```yaml
apiVersion: agents.submilli.ai/v1
kind: Volume
metadata:
  space: pied-piper
  name: billing-reports
spec:
  storage: managed
  access: read_write
  size_limit: 5Gi
  instructions: Write generated CSV billing audits into the customer's folder.
```

Attach the Volume on the `Agent` and grant `fs.*` Capabilities (`fs.read`, `fs.write`, `fs.stat`, `fs.list`, `fs.mkdir`, `fs.remove`, `fs.move`) for the guest path:

```yaml title="Agent (fragment)"
spec:
  root:
    ephemeral: { size: 1Gi }
  mounts:
    /reports:
      volume: { volume: billing-reports }
      sub_path: "/${vars.customerId}"
      access: read_write
  permissions:
    default: deny
    main:
      - capability: fs.read
        filter: 'path glob "/reports/*"'
        action: allow
      - capability: fs.write
        filter: 'path glob "/reports/*"'
        action: allow
```

Mounts hold hard directory and access bounds (`host_path` volumes can only be declared by the operator, and host paths never appear inside the sandbox). An agent mount can narrow a `read_write` Volume to `read_only`, and cannot widen a `read_only` Volume to `read_write`. If the Volume includes `instructions`, the node appends that text to the agent's prompt.

## Wire sealed Secrets, OAuth, and `auth_proxy`

Model-written code and attached Packages handle secrets through separate paths.

Code in `main` cannot import `submilli:secrets` or call `secrets.get`. Instead, you declare `auth_proxy` rules on the agent so the server injects credentials into outbound HTTPS requests that match a lowercase `host` (first match wins). Attached Packages never get `auth_proxy` headers. A Package reads its secrets with `secrets.get`, checked against that Package's own rules under `spec.permissions["@scope/pkg"]`.

Add a Space `Secret` under **Setup** -> **Secrets** in the Console, or apply a YAML document with a write-only `value` (subsequent reads return `value_set: true`):

```yaml
apiVersion: agents.submilli.ai/v1
kind: Secret
metadata:
  space: pied-piper
  name: billing-api-key
spec:
  type: opaque
  value: "sk_live_replace_me"
```

Bind that secret on the `Agent` and pair an `auth_proxy` rule with an `http.*` allow rule (`auth_proxy` does not open network access on its own):

```yaml title="Agent (fragment)"
spec:
  secrets:
    BILLING_API_KEY: { secret: billing-api-key }
  auth_proxy:
    - host: billing.pied-piper.example
      auth: { bearer: BILLING_API_KEY }
  permissions:
    default: deny
    main:
      - capability: http.get
        filter: 'host == "billing.pied-piper.example"'
        action: allow
```

Basic auth uses `auth: { basic: { username: "...", password: "SECRET_NAME" } }`. Custom `headers` and `query` maps accept `${secrets.NAME}` placeholders. Proxied hosts require HTTPS and block cross-origin redirects so credentials do not leak to another domain.

For third-party OAuth (`OAuthProvider` presets `slack`, `github`, `linear`, `notion`, `google`, or `custom`), bind secrets with `{ oauth: { provider: github, scopes: [repo], binding: per_user } }` or `per_session`. If a team wants one shared admin-connected account across runs, define a `type: oauth_secret` Secret and link it under **Setup** -> **Secrets** -> **OAuth connections**. For per-run caller credentials that clear when the session ends, use `spec: { type: opaque, session: {} }`.

## Verify attached Capabilities

Check that the agent validates cleanly and reaches only the Capabilities you granted:

1. Run a dry run (Console **Review**, `POST /v1/documents?dry_run=true`, or Workspace MCP `dry_run_resources`). Check `outcomes` to confirm there are no `rejected` entries, inspect `outcomes[].applied.validity` (`state: "valid"` on the agent and any entry points), and check `agents[].after` to make sure no existing agent became `invalid` from a missing Space grant or dropped permission.
2. Call `list_capabilities` over Workspace MCP (passing `space` and `packages`) or `GET /v1/spaces/{space}/capabilities?packages=@pied-piper/billing` (comma-separated Package names; omitting `packages` returns built-in capabilities only without the Package's declared operations) to check exact Capability names and filter fields.
3. Attach a Console `Channel` to your test agent (or configure an API trigger) and run one test turn that calls the attached Package, `@mcp/<alias>` tool, or `/reports` mount. Open the session's **Steps** evidence pane and verify the executed TypeScript **Program**, the step return output in **What came out** (and any approval card if an `ask-*` rule matched), and the absence of raw secret values in the transcript. (Console **Steps** records executed code, step results or errors, and approval cards rather than a separate per-call allow/deny log.)

## Next steps

- Tighten argument filters and add `ask-human` or `ask-admin` gates in [Permissions and approvals](/docs/agents/permissions-and-approvals/).
- Read the full field list for `Package`, `McpServer`, `Volume`, `Secret`, and `OAuthProvider` in [Resources](/docs/agents/reference/resources/).
- Learn how credential sealing and sandbox isolation work under the hood in [Security architecture](/docs/agents/security/).
