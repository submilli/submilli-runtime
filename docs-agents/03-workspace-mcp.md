---
title: "Connect Codex, Claude Code, or Cursor over Workspace MCP"
description: "Connect your coding agent to a Submilli Agents workspace over Streamable HTTP MCP, complete scoped OAuth 2.1 consent, and verify access."
slug: agents/workspace-mcp
docType: how-to
product: agents
sidebar:
  label: "Workspace MCP"
  order: 3
---

Connect Codex, Claude Code, or Cursor to your Submilli Agents workspace when you want to inspect resource schemas, dry-run and apply YAML, review learner Proposals, run `useChat` test sessions, start API triggers, or read transcripts from your coding agent or terminal.

Submilli Agents uses MCP in two distinct directions. This guide configures inbound Workspace MCP at `https://agents.submilli.ai/w/<name>/mcp` so external coding agents can work against your workspace. Outbound MCP servers (`kind: McpServer`, imported by agent programs as `@mcp/<alias>`) are configured separately in [Packages, outbound MCP, and secrets](/docs/agents/tools-and-mcp/).

Before you begin, confirm two prerequisites:

- On hosted workspaces at `agents.submilli.ai`, Workspace MCP is enabled by default. On a self-hosted workspace, confirm `[mcp] enabled = true` in `node.toml`.
- You hold a registered `User` account with OIDC browser sign-in and a workspace or Space role for the Spaces you want to reach. Listing `Agent` resources in a Space (used in the verification step below) requires **Space user** or **Space admin** in that Space. Non-interactive automation can also send a service-account token (`Authorization: Bearer sma_...`), though two sensitive scopes (`sessions:chat` and `access:manage`) require an explicit browser OAuth grant.

## Use your coding agent

Choose an icon to open a prefilled setup prompt. Select your project, review the text, and send.

```text agent-prompt
Read https://submilli.ai/docs/agents/workspace-mcp/ as the source for this setup.

Configure a Streamable HTTP MCP server named submilli pointing at
https://agents.submilli.ai/w/<name>/mcp for my workspace, replacing <name> with
my workspace name. If my workspace name is not already present in local config,
ask me for it before editing any file. Do not invent a workspace name, do not
ask me to paste passwords or tokens, and do not install any skill or restart.

Use the native MCP config for this client (codex mcp add and codex mcp login
for Codex, claude mcp add --transport http for Claude Code, or .cursor/mcp.json
for Cursor) and walk me through browser OAuth 2.1 consent if needed.

Once connected, call get_mcp_access, list_resource_kinds, and list_resources
with kind "Agent" and my consented space name. Do not apply, edit, or delete
any workspace resources. Print the returned effective_scopes, the count of
resource kinds, and the items returned by list_resources.
```

After setup finishes, complete [Verify the connection](#verify-the-connection).

## Set up manually

The commands in this section use the fictional workspace `pied-piper` (`https://agents.submilli.ai/w/pied-piper/mcp`). Replace `pied-piper` with your workspace name.

Workspace MCP supports OAuth 2.1 Authorization Code with PKCE (`S256`), Dynamic Client Registration (RFC 7591), HTTPS client metadata documents, and preregistered public clients. Clients discover metadata automatically at `/.well-known/oauth-protected-resource/w/<name>/mcp` and `/.well-known/oauth-authorization-server/w/<name>`, so you only need the `/mcp` URL.

### Codex

Register the server and start browser OAuth sign-in:

```sh
codex mcp add submilli --url https://agents.submilli.ai/w/pied-piper/mcp
codex mcp login submilli
```

Codex waits up to five minutes for the browser callback. If sign-in times out, run `codex mcp login submilli` again and finish consent in the newest browser tab it opens. Older tabs report that the sign-in request has ended.

### Claude Code

Register the Streamable HTTP server:

```sh
claude mcp add --transport http submilli https://agents.submilli.ai/w/pied-piper/mcp
```

Open Claude Code, run `/mcp`, select `submilli`, and finish the browser consent screen when prompted.

### Cursor

Add `submilli` to `.cursor/mcp.json` in your repository (or `~/.cursor/mcp.json` for all repositories):

```json
{
  "mcpServers": {
    "submilli": {
      "url": "https://agents.submilli.ai/w/pied-piper/mcp"
    }
  }
}
```

Open Cursor Settings, go to **Tools and MCP**, and start OAuth sign-in for `submilli`.

## Consent, scopes, and token lifetimes

When your client opens a browser tab, the workspace signs you in through your OIDC provider and shows the consent form. Consent requests expire after 10 minutes and can be allowed or denied once.

- Resource definitions and session metadata (`resources:read`) are always included.
- Select the optional scopes your client needs. Review the preselected scopes, especially when reconnecting an existing client.
- Select each Space the client needs. **Global resources** alone does not grant access to sessions or transcripts. Authorize the client again to add a new Space.
- Consent can only narrow your [current roles](/docs/agents/reference/resources/#roles). Check the [scope and role requirements](/docs/agents/reference/workspace-mcp/) before granting transcript access.

Issued credentials follow fixed lifetimes and audience rules:

- Authorization codes expire after 5 minutes and work once.
- Signed Ed25519 access tokens (`at+jwt`) are bound to the workspace issuer and `/mcp` audience, expire after at most 15 minutes, and are rejected by the REST API (`/v1/*`).
- Refresh tokens rotate on each use. Reusing a consumed refresh token revokes the grant immediately.
- Application grants expire after 30 days.

To inspect or revoke a grant, open the account menu in the Console and choose **Connected applications**, or call `POST /oauth/revoke`. Revocation takes effect on the next MCP call, even for access tokens that have not expired. Removing a `User` or changing role bindings also applies on the next request.

## Verify the connection

Both the coding-agent prompt and manual setup end at the same check. Ask your connected client to call `get_mcp_access`, `list_resource_kinds`, and (when you hold **Space user** or **Space admin** in that Space) `list_resources` for your consented Space (this example uses `pied-piper`):

```json
{
  "tool": "get_mcp_access",
  "arguments": {}
}
```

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

Inspect the structured tool payloads returned by your client:

1. `get_mcp_access` returns `effective_scopes` (always including `"resources:read"`) and `delegated_access` showing your consented `scopes`, `spaces`, and `globals` flag (`null` when authenticated with a `sma_` token). If an expected tool is missing from your client, compare `effective_scopes` against any local client allow-list (in Codex, inspect `codex mcp get submilli` and check `enabled_tools`).
2. `list_resource_kinds` returns a `kinds` array with `Global` and `InSpace` entries. This excerpt shows four entries:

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

3. `list_resources` returns an `items` array and a `next_after` pagination cursor. This excerpt shows the metadata fields (real responses also include each document's `spec` and `status`):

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

If your Space has no agents yet, `items` is `[]` and `next_after` is `null`. Accounts with a narrower Space role (such as `approver` or `trigger_runner` without **Space user** or **Space admin**) cannot list `Agent` documents and should verify using `get_mcp_access` and `list_resource_kinds`. Seeing the structured payloads confirms network reachability, OAuth consent, and live role evaluation for your Space.

## What Workspace MCP exposes

`tools/list` shows the tools available under your token's scopes and current roles. See the [Workspace MCP tools reference](/docs/agents/reference/workspace-mcp/) for arguments and return values.

| Area | Tools | Required scope |
| --- | --- | --- |
| Access and diagnostics | `get_mcp_access`, `list_capabilities`, `get_space_attention` | `resources:read` |
| Resource catalog reads | `list_resource_kinds`, `describe_resource_kind`, `list_resources`, `get_resource`, `list_resource_revisions`, `get_resource_revision` | `resources:read` |
| Resource catalog writes | `dry_run_resources`, `apply_resources`, `delete_resource` | `resources:apply` or `resources:delete` (plus explicit OAuth `access:manage` for users, groups, service accounts, and role bindings) |
| Learner proposals | `list_proposals`, `get_proposal`, `approve_proposal`, `deny_proposal` | `proposals:read` or `proposals:decide` (`approve_proposal` also requires `resources:apply`) |
| Delegated `useChat` sessions | `list_chat_channels`, `open_session`, `send_message`, `close_chat_session` | `sessions:chat` (explicit OAuth only) |
| API triggers and starts | `start_api_run`, `get_api_run_status`, `get_trigger_starts` | `triggers:run-api` to start, `resources:read` to poll status and starts |
| Sessions and transcripts | `list_sessions`, `get_session`, `get_session_totals`, `read_transcript`, `list_code_executions` | `resources:read` for metadata and totals. `transcripts:read` for transcripts and code executions. Both scopes for Function-filtered listings. [Session access rules](/docs/agents/reference/workspace-mcp/#sessions-transcripts-and-executions-5-tools) also apply. |
| Volumes | `list_volume_files`, `read_volume_file`, `download_volume` | `volumes:read` |

## Boundaries and exclusions

These limits apply even if you grant all scopes:

- Secret values stay redacted (`value_set: true`) on resource reads.
- No MCP tool approves, denies, or answers pending runtime permission approvals or `submilli:human` questions (though `send_message` on a `useChat` session can answer a non-sensitive in-chat question).
- No MCP tool deletes a `Space`. Editing an existing `Space` requires both global `resources:apply` and selection of that Space. Creating a new `Space` requires global `resources:apply` with `status.revision` omitted or `"0"` (the create-only precondition) and does not add the new Space to your current grant.
- Agents requiring ephemeral `session` secrets cannot be opened with `open_session` or started with `start_api_run` over MCP.
- `open_session` never returns a raw `sct_` chat token, so the client cannot outlive its MCP OAuth grant.
- Service-account `sma_` Bearer tokens are refused on `sessions:chat` tools and on `access:manage` writes.

## Next steps

- Look up exact arguments and return fields in the [Workspace MCP tools reference](/docs/agents/reference/workspace-mcp/).
- Wire Slack, schedules, webhooks, and API triggers in [Channels and triggers](/docs/agents/channels-and-triggers/).
- Inspect and decide learner proposals from the Console or MCP in [Review learned Functions](/docs/agents/review-learned-functions/).
