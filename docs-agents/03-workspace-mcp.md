---
title: "Connect Claude Code, Cursor, or Codex over Workspace MCP"
description: "Connect your coding agent to a Submilli Agents workspace over MCP, sign in through your browser, and verify access."
slug: agents/workspace-mcp
docType: how-to
product: agents
sidebar:
  label: "Workspace MCP"
  order: 3
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "5d929064d9ae4962c8cb1d5dd0718072ebe9df83c0ca9061dfc38a1d271be0b3"
  confirmedAt: "2026-12-07T15:00:00Z"
---

Connect Codex, Claude Code, or Cursor to a Submilli Agents workspace over Streamable HTTP MCP when you prefer editing agent definitions, Functions, and Skills from your own editor or terminal. A connected coding agent can inspect resource schemas, run YAML dry runs, read session transcripts, and browse volume files without leaving your workspace tooling.

Submilli Agents uses MCP in two separate directions. This page sets up inbound Workspace MCP at `https://agents.submilli.ai/w/<name>/mcp` so external coding agents can manage resources in your workspace. Outbound MCP servers (`kind: McpServer`, imported inside agent programs as `@mcp/<alias>`) are configured separately inside the workspace.

Before starting, confirm that your workspace has `[mcp]` enabled (enabled on hosted workspaces at `agents.submilli.ai`) and that you have a registered `User` account with OIDC browser sign-in plus space or workspace roles for the resources you want to inspect or change. Automation clients can also reach `/mcp` using a service-account token (`Authorization: Bearer sma_...`), inheriting that service account's live space roles.

## Use your coding agent

Choose an icon to open a prefilled prompt. Select your project, review, and send.

```text agent-prompt
Read https://submilli.ai/docs/agents/workspace-mcp/ as the source for this setup.

Configure a Streamable HTTP MCP server named submilli pointing at
https://agents.submilli.ai/w/<name>/mcp for my workspace, replacing <name> with
my workspace name. If my workspace name is not already present in local config,
ask me for it before editing any configuration file. Do not invent a workspace
name, do not ask me to paste passwords or tokens, and do not install any extra
skill or require a restart.

Use the native MCP configuration for this coding agent (codex mcp add and
codex mcp login for Codex, claude mcp add --transport http for Claude Code, or
.cursor/mcp.json for Cursor) and guide me through the OAuth 2.1 browser consent
flow if sign-in is required.

Once connected, verify the setup by calling list_resource_kinds with no
arguments, then calling list_resources with kind "Agent" and my consented space
name. Do not apply, edit, or delete any workspace resources during setup. Print
the count of returned resource kinds and the items returned by list_resources so
I can verify both payloads.
```

After setup, complete [Verify the connection](#verify-the-connection).

## Set up manually

The commands below use the fictional workspace name `pied-piper` in the example URL `https://agents.submilli.ai/w/pied-piper/mcp`. Replace `pied-piper` with your workspace name.

Workspace MCP supports OAuth 2.1 Authorization Code with PKCE (`S256`), Dynamic Client Registration (RFC 7591), HTTPS client metadata documents, and preregistered public clients. Clients discover protected-resource metadata at `/.well-known/oauth-protected-resource/w/<name>/mcp` and authorization-server metadata at `/.well-known/oauth-authorization-server/w/<name>` automatically, so you only configure the `/mcp` URL.

### Codex

Register the server and start the browser OAuth flow:

```sh
codex mcp add submilli --url https://agents.submilli.ai/w/pied-piper/mcp
codex mcp login submilli
```

If browser sign-in times out, run `codex mcp login submilli` again and finish consent in the newest browser tab it opens. Older tabs report that the sign-in request has ended.

### Claude Code

Register the Streamable HTTP server:

```sh
claude mcp add --transport http submilli https://agents.submilli.ai/w/pied-piper/mcp
```

Open Claude Code, run `/mcp`, choose `submilli`, and finish the browser consent screen when prompted.

### Cursor

Add `submilli` to `.cursor/mcp.json` in your project (or `~/.cursor/mcp.json` for all projects):

```json
{
  "mcpServers": {
    "submilli": {
      "url": "https://agents.submilli.ai/w/pied-piper/mcp"
    }
  }
}
```

Open Cursor Settings, open **Tools and MCP**, and start OAuth sign-in for `submilli` in your browser.

## Consent, tokens, and revocation

When your coding agent opens a browser window to connect, the workspace node signs you in through your OIDC provider and shows the **Connect** consent form.

- Resource definitions and session metadata (`resources:read`) are always part of an MCP grant.
- Optional checkboxes appear for `resources:apply`, `resources:delete`, `transcripts:read`, and `volumes:read` whenever the client requests them (clients that omit scopes request all five). By default, `resources:apply` and `transcripts:read` start checked unless your workspace changes `[mcp.oauth]` defaults. Configuration alone never preselects `resources:delete` or `volumes:read`.
- Under **Spaces**, pick one or more spaces you can see, **Global resources**, or both. You must select at least one option. Spaces added after consent stay inaccessible until you authorize the application again.
- Delegated consent only narrows your live workspace and space roles. It never adds permissions your account does not hold.

Tokens have the following lifetimes and access limits:

- Authorization codes expire after 5 minutes and work once.
- Signed Ed25519 access tokens (`at+jwt`) are bound to the workspace issuer and MCP audience (`.../w/<name>/mcp`), expire after at most 15 minutes, and are rejected by the REST API (`/v1/*`).
- Refresh tokens rotate on each use. Reusing a consumed refresh token revokes the entire application grant immediately.
- Application grants expire after 30 days.

To inspect or revoke a grant, open your account menu in the Console and select **Connected applications** (or call `POST /oauth/revoke`). Revocation takes effect on the next MCP request, including for access tokens that have not expired yet. Removing a `User` or editing its roles also takes effect on the next call. To change selected spaces or scopes, connect again from the application.

## Shipped tools and scopes

Workspace MCP exposes 15 tools across 5 OAuth scopes in v0.1.50. Tool discovery is filtered by your token's scopes and live roles.

| Tool | Required scope | Purpose |
| --- | --- | --- |
| `list_resource_kinds` | `resources:read` | List all 27 resource kinds and their placement (`Global` or `InSpace`). |
| `describe_resource_kind` | `resources:read` | Read document schemas and examples for a resource kind before writing changes. |
| `list_resources` | `resources:read` | List authorized definitions with secret values redacted. Pass `granted_to` for global resources granted to a space. |
| `get_resource` | `resources:read` | Read one definition, optionally at a specific `revision`. Secret values are never returned. |
| `list_resource_revisions` | `resources:read` | List the revision history of a resource definition. |
| `get_resource_revision` | `resources:read` | Read a specific historical revision of a resource definition. |
| `list_sessions` | `resources:read` | List session metadata in a space, filtered by agent, channel, trigger, opener, status, and Unix creation timestamps. Returns no conversation content. |
| `get_session` | `resources:read` | Inspect session status and counters without transcript text, session variables, or run result text. |
| `dry_run_resources` | `resources:apply` | Validate JSON documents or a YAML stream and inspect affected agents without modifying stored resources. |
| `apply_resources` | `resources:apply` | Apply JSON documents or a YAML stream. Include `status.revision` for conditional edits. Outcomes are per document, not an atomic batch. |
| `delete_resource` | `resources:delete` | Delete an authorized resource definition, excluding access-management resources and Spaces. |
| `read_transcript` | `transcripts:read` | Read paginated transcript cycles, tool calls, and results. Oversized entries can be fetched in base64 JSON chunks by `sequence` and `offset`. |
| `list_volume_files` | `volumes:read` | Browse a volume directory. Pass `granted_to` for a global volume granted to a selected space. |
| `read_volume_file` | `volumes:read` | Read a bounded text preview from a volume file, with explicit binary and truncation indicators. |
| `download_volume` | `volumes:read` | Download a gzip tar archive of a volume in base64 chunks using an owner-bound, single-use continuation cursor that expires after 10 minutes. |

Tool audit events record the principal, application identity, tool name, and success status without logging tool arguments, tokens, transcript text, or file contents.

## What Workspace MCP cannot do

Workspace MCP covers resource inspection, validated resource edits, transcript reads, and volume reads only.

- Secret values stay redacted. `Secret` and `GlobalSecret` reads report `value_set: true` and never return raw values.
- No MCP tool starts a session, sends a chat message, stops or deletes a session, or fires a trigger.
- No MCP tool approves, denies, or answers pending runtime approvals or human questions.
- Access-management mutations are refused (`User`, `Group`, `ServiceAccount`, `ClusterRoleBinding`, and `SpaceRoleBinding`).
- Deleting a `Space` is refused. Editing an existing `Space` requires both **Global resources** apply consent and explicit selection of that space. Creating a new `Space` requires **Global resources** apply consent with an absence precondition (`revision: "0"`) and does not expand the application's space consent.
- MCP access tokens cannot call REST API endpoints under `/v1/*`.

## Verify the connection

Both the automated prompt and manual setup end at the same check. Ask your connected coding agent to call `list_resource_kinds` with no arguments, then call `list_resources` for your consented space (this example uses `pied-piper`):

```json
{
  "tool": "list_resource_kinds",
  "arguments": {}
}
```

```json
{
  "tool": "list_resources",
  "arguments": {
    "kind": "Agent",
    "space": "pied-piper"
  }
}
```

Inspect the structured tool results returned by your client instead of relying on a summary sentence.

1. `list_resource_kinds` returns a `kinds` array of 27 entries. This excerpt shows four entries:

```json
{
  "kinds": [
    { "kind": "Cluster", "placement": "Global" },
    { "kind": "Space", "placement": "Global" },
    { "kind": "Agent", "placement": "InSpace" },
    { "kind": "Function", "placement": "InSpace" }
  ]
}
```

2. `list_resources` returns an `items` array and a `next_after` pagination cursor. This excerpt shows resource identity and pagination fields:

```json
{
  "items": [
    {
      "apiVersion": "agents.submilli.ai/v1",
      "kind": "Agent",
      "metadata": { "name": "billing-helper", "space": "pied-piper" }
    }
  ],
  "next_after": null
}
```

If your space has no agents yet, `items` is `[]` and `next_after` is `null`. Seeing both payloads confirms that your client can reach the workspace and read resources in the selected space. If you used browser sign-in, it also confirms that OAuth connection.

## Next steps

- Create your first agent in the Console with the [Quickstart](/docs/agents/quickstart/).
- Read [How agents learn](/docs/agents/learning/) to see how learners propose Functions from programs that worked in completed sessions.
- Review permission rules, vault isolation, and approvals in [Security, permissions, and approvals](/docs/agents/security/).
