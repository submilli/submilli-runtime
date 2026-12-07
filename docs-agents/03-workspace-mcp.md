---
title: "Connect Claude Code, Cursor, or Codex over Workspace MCP"
description: "Connect your coding agent to a Submilli Agents workspace over OAuth 2.1 Streamable HTTP MCP, review all 15 shipped tools and 5 scopes, and verify access."
slug: agents/workspace-mcp
docType: how-to
product: agents
sidebar:
  label: "Workspace MCP"
  order: 3
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "55479a6bd618a97ea01b32d0bf59551358eecb130bdf76154112280914d24648"
  confirmedAt: "2026-12-07T13:00:00Z"
---

Engineers who maintain agent definitions, Functions, Skills, and debugging workflows in a local editor can connect Codex, Claude Code, or Cursor directly to a Submilli Agents workspace over Streamable HTTP MCP. Once connected, your coding agent can read resource schemas, dry-run YAML changes, inspect session transcripts, and browse volume files from your terminal or IDE.

Submilli Agents uses MCP in two distinct directions. This guide configures **inbound Workspace MCP** at `https://agents.submilli.ai/w/<name>/mcp`, which lets external coding agents inspect and manage your workspace. Outbound MCP servers (`kind: McpServer`, imported by agent programs as `@mcp/<alias>`) are separate and live inside your workspace configuration.

Before connecting, make sure you have a Submilli Agents workspace URL with `[mcp]` enabled (enabled on hosted workspaces at `agents.submilli.ai`) and a registered `User` account with browser OIDC sign-in plus space or workspace roles covering the resources you intend to read or edit. Automation clients can also authenticate to the same `/mcp` endpoint with a service-account API token sent as `Authorization: Bearer sma_...`, which retains that service account's live space roles.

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

The examples in this section use the Pied Piper workspace at `https://agents.submilli.ai/w/pied-piper/mcp`. Replace `pied-piper` with your workspace name.

Workspace MCP supports OAuth 2.1 Authorization Code with PKCE (`S256`), Dynamic Client Registration (RFC 7591), HTTPS client metadata documents, and preregistered public clients. Clients discover protected-resource metadata at `/.well-known/oauth-protected-resource/w/<name>/mcp` and authorization-server metadata at `/.well-known/oauth-authorization-server/w/<name>` automatically, so you only need the `/mcp` URL.

### Codex

Register the server and start the browser OAuth sign-in flow:

```sh
codex mcp add submilli --url https://agents.submilli.ai/w/pied-piper/mcp
codex mcp login submilli
```

Codex waits up to 5 minutes for its local OAuth callback. If you finish consent after that window, run a fresh `codex mcp login submilli`, use only the newest browser tab it opens, and complete consent within 5 minutes. Older tabs report that the sign-in request has ended.

### Claude Code

Register the Streamable HTTP server:

```sh
claude mcp add --transport http submilli https://agents.submilli.ai/w/pied-piper/mcp
```

Open Claude Code, run `/mcp`, choose `submilli`, and complete the browser consent screen when prompted.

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

When your coding agent opens your browser to connect, the workspace node signs you in through your workspace's existing OIDC provider and displays the **Connect** consent form.

- Resource definitions and session metadata (`resources:read`) are always included in an MCP grant.
- Optional checkboxes appear for `resources:apply`, `resources:delete`, `transcripts:read`, and `volumes:read` whenever the client asks for them (clients that omit scopes request all five). By default, `resources:apply` and `transcripts:read` are preselected unless your workspace changes `[mcp.oauth]` defaults. Configuration alone never preselects `resources:delete` or `volumes:read`.
- Under **Spaces**, choose one or more spaces you can see, choose **Global resources**, or choose both. You must select at least one option. Spaces created after you consent remain inaccessible until you authorize the application again.
- Delegated consent only narrows your live workspace and space roles. It never grants permissions your user account does not already hold.

The authorization server enforces strict token lifetimes and audience separation.

- Authorization codes expire after 5 minutes and work once.
- Signed Ed25519 access tokens (`at+jwt`) are bound to the workspace issuer and MCP audience (`.../w/<name>/mcp`), expire after at most 15 minutes, and are rejected by the REST API (`/v1/*`).
- Refresh tokens rotate on each use. Reusing a consumed refresh token revokes the entire application grant immediately.
- Application grants expire after 30 days.

To inspect or revoke a grant at any time, open your account menu in the Console and select **Connected applications** (or call `POST /oauth/revoke`). Selecting **Revoke** takes effect on the next MCP request, including for access tokens that have not expired yet. Removing a `User` or changing its roles also takes effect on the next call. To change selected spaces or scopes, connect again from the application.

## Shipped tools and scopes

Workspace MCP exposes 15 tools across 5 OAuth scopes in v0.1.50. The server filters tool discovery by the scopes granted to your token and your live roles.

| Tool | Required scope | Purpose |
| --- | --- | --- |
| `list_resource_kinds` | `resources:read` | Discover all 27 resource kinds and their placement (`Global` or `InSpace`). |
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

Workspace MCP is deliberately limited to resource inspection, validated resource edits, transcript reads, and volume reads.

- Secret values stay redacted. `Secret` and `GlobalSecret` reads report `value_set: true` and never return raw secret values.
- No MCP tool starts a session, sends a chat message, stops or deletes a session, or fires a trigger.
- No MCP tool approves, denies, or answers pending runtime approvals or human questions.
- Access-management mutations are blocked. Creating, updating, or deleting `User`, `Group`, `ServiceAccount`, `ClusterRoleBinding`, and `SpaceRoleBinding` resources through MCP is refused.
- Deleting a `Space` is refused. Editing an existing `Space` requires both **Global resources** apply consent and explicit selection of that space. Creating a new `Space` requires **Global resources** apply consent with an absence precondition (`revision: "0"`) and does not expand the application's space consent.
- MCP access tokens cannot call REST API endpoints under `/v1/*`.

## Verify the connection

Both the automated prompt and manual setup end at this same check. Ask your connected coding agent to call `list_resource_kinds` with no arguments, then call `list_resources` for your consented space (this example uses `pied-piper`):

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

1. `list_resource_kinds` returns an object with a `kinds` array of 27 entries, each naming a `kind` and its `placement` (`"Global"` or `"InSpace"`):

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

2. `list_resources` returns an `items` array and a `next_after` pagination cursor:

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

If your space has no agents yet, `items` is an empty array `[]` and `next_after` is `null`. Seeing both structured payloads confirms OAuth 2.1 sign-in, workspace routing, and space-scoped `resources:read` authorization are working.

## Next steps

- Create your first agent in the Console with the [Quickstart](/docs/agents/quickstart/).
- See how offline learners turn repeated sessions into Functions in [How agents learn](/docs/agents/learning/).
- Review permission rules, vault isolation, and approvals in [Security, permissions, and approvals](/docs/agents/security/).
