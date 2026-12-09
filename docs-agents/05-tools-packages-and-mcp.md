---
title: "Tools, Packages, and outbound MCP"
description: "Grant and attach GitHub Packages, outbound Streamable HTTP MCP servers, Volumes, sealed Secrets, and auth_proxy rules to a Submilli Agent."
slug: agents/tools-and-mcp
docType: how-to
product: agents
sidebar:
  label: "Tools and outbound MCP"
  order: 5
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "6e0c408792cbb93ebacd78495dc44ca7dd36970404232e1606f4d243acbc7173"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

By default, an agent running inside Submilli Agents can only run pure TypeScript math and logic inside its sandbox. To call internal billing services, read shared files, or query external SaaS tools, you attach Packages, outbound MCP servers, Volumes, and sealed Secrets.

Resources follow a two-step authority chain. A workspace admin registers shared global resources (`Package`, `McpServer`, `GlobalVolume`, `GlobalSecret`, `OAuthProvider`) and lists approved names in `Space.spec.grants`. A space admin then attaches a subset of those granted items on an `Agent` and writes permission rules for them.

Before starting, confirm that you have:

- Workspace admin rights (or an admin who has already declared and granted the Package, `McpServer`, or `OAuthProvider` to your Space).
- Space admin rights to edit your `Agent`, `Secret`, and `Volume` resources.

## Use your coding agent

If your editor or terminal is connected over [Workspace MCP](/docs/agents/workspace-mcp/) with `resources:apply`, open a prefilled prompt to wire a Package, outbound MCP server, Volume, or `auth_proxy` rule safely with a dry run first.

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

Next, the workspace admin grants the Package on the `Space`:

```yaml
apiVersion: agents.submilli.ai/v1
kind: Space
metadata:
  name: pied-piper
spec:
  grants:
    packages:
      - "@pied-piper/billing"
```

Finally, the space admin attaches `@pied-piper/billing` on the `Agent` and grants `main` permission to call its Capabilities (plus any `http.*` or `secrets.get` rules the Package itself requires under its own caller key):

```yaml
apiVersion: agents.submilli.ai/v1
kind: Agent
metadata:
  space: pied-piper
  name: billing-helper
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

Only top-level Packages listed on the `Agent` are importable by `main`. Transitive Package dependencies provide types only.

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

Second, a space admin binds the granted server under `Agent.spec.mcp.<alias>` and adds `mcp.<alias>` permission rules for `main`. The filter context exposes `tool` (the MCP tool name) and `transport` (`"streamable_http"`):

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

1. Run a dry run (Console **Review**, `POST /v1/documents?dry_run=true`, or Workspace MCP `dry_run_resources`). Verify `status.validity.state` is `valid`, with no missing Space grants or rules pointing to unselected Packages.
2. Call `list_capabilities` over Workspace MCP (passing `space` and `packages`) or `GET /v1/spaces/{space}/capabilities` to check exact Capability names and filter fields.
3. Run one test turn in Console chat (or an API trigger) that calls the attached Package, `@mcp/<alias>` tool, or `/reports` mount. Open the session's **Steps** evidence pane and verify the executed TypeScript, the allowed Capability check, and the absence of raw secret values in the transcript.

## Next steps

- Tighten argument filters and add `ask-human` or `ask-admin` gates in [Permissions and approvals](/docs/agents/permissions-and-approvals/).
- Read the full field list for `Package`, `McpServer`, `Volume`, `Secret`, and `OAuthProvider` in [Resources](/docs/agents/reference/resources/).
- Learn how credential sealing and sandbox isolation work under the hood in [Security architecture](/docs/agents/security/).
