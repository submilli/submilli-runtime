---
title: "Workspace MCP tools reference"
description: "Workspace MCP tools, OAuth 2.1 scopes, role requirements, arguments, return payloads, and error codes."
slug: agents/reference/workspace-mcp
docType: reference
product: agents
sidebar:
  label: "Workspace MCP tools"
  order: 12
---

Workspace MCP serves tools over stateless Streamable HTTP JSON at `/mcp` (`https://agents.submilli.ai/w/<workspace>/mcp` on hosted Submilli Agents). Tool schemas reject unknown arguments (`additionalProperties: false`). Non-object tool outputs (arrays) are returned wrapped in `{"items": [...]}`. Unknown fields and incorrectly typed arguments fail at JSON-RPC parameter deserialization (`invalid_params`, code `-32602`). Missing required semantic arguments (such as omitting `kind` on `describe_resource_kind`), domain rejections, and authorization failures return a structured tool error (`isError: true`) with `{"code": string, "message": string, "path": string | null}` (for example `code: "invalid"`).

For client setup in Codex, Claude Code, and Cursor, see [Connect Codex, Claude Code, or Cursor over Workspace MCP](/docs/agents/workspace-mcp/).

## OAuth 2.1 scopes and discovery

- Discovery metadata lives at `GET /.well-known/oauth-protected-resource/w/<workspace>/mcp` and `GET /.well-known/oauth-authorization-server/w/<workspace>` (or without `/w/<workspace>` on single-tenant hosts).
- Authorization server routes are `/oauth/register`, `/oauth/authorize`, `/oauth/approve`, `/oauth/token`, `/oauth/revoke`, and `/oauth/jwks`.
- Consent requests expire after 10 minutes, authorization codes last 5 minutes (single-use), Ed25519 `at+jwt` access tokens (`aud = {issuer}/mcp`) last up to 15 minutes, refresh tokens rotate on use (reuse revokes the grant), and application grants last 30 days.
- If the client omits `scope`, it requests all scopes. The `[mcp.oauth]` setting `default_scopes` in `node.toml` can narrow the preselected optional scopes. Reconnecting the same client while a prior grant is active combines the configured default scopes (`resources:read`, plus enabled defaults from `resources:apply` and `transcripts:read`) with the scopes, Spaces, and global selection from the latest active grant.
- Selecting **Global resources** does not grant session or transcript access across every Space. Session and transcript tools resolve the session's Space, require explicit selection of that Space in the OAuth grant, and enforce OAuth scopes and live roles independently: **Space admin**, **Space user**, and **Space improver** have live session-read access across the Space (covering `list_sessions`, `get_session`, `get_session_totals`, and `list_code_executions` once the required OAuth scope is granted), whereas **Console user** and **Assistant user** are limited to their own sessions. Full transcript reads (`read_transcript`) require live transcript-read rights (**Space admin** or **Space improver** for all sessions, or opener ownership for own sessions).
- `tools/list` advertises only tools whose required scopes are present in the caller's effective scopes (intersection of OAuth grant and live roles).

| Scope | Target | Default ticked on consent | OAuth grant required (`sma_` refused) | Purpose |
| --- | --- | --- | --- | --- |
| `resources:read` | Spaces and/or globals | Always granted | No | Read resource schemas, active/historical revisions, session metadata, totals, trigger starts, and Space attention |
| `resources:apply` | Spaces and/or globals | Yes (configurable) | No | Dry-run and apply resource documents (also required alongside `proposals:decide` for `approve_proposal`) |
| `resources:delete` | Spaces and/or globals | No | No | Delete eligible resources (never deletes a `Space`) |
| `access:manage` | Spaces and/or globals | No | **Yes** | Combined with `resources:apply` or `resources:delete` to change `User`, `Group`, `ServiceAccount`, `ClusterRoleBinding`, or `SpaceRoleBinding` |
| `proposals:read` | Spaces only | No | No | List learner proposals and inspect before/after diffs |
| `proposals:decide` | Spaces only | No | No | Deny proposals with feedback, and (with `resources:apply`) approve proposals |
| `triggers:run-api` | Spaces only | No | No | Start API triggers with declared `variables` and `idempotency_key` |
| `sessions:chat` | Spaces only | No | **Yes** | Discover `useChat` channels, open sessions, send text messages, and close them as opener |
| `transcripts:read` | Spaces only (explicit Space selection required) | Yes (configurable) | No | Read paginated transcripts (`read_transcript`), filter `list_sessions` by `function`, and list code executions (`list_code_executions`). Live roles apply independently: `read_transcript` and `function`-filtered `list_sessions` enforce live transcript-read rights (`admin`/`space_improver` all Space sessions, opener own sessions only), whereas `list_code_executions` enforces live session-read rights (`admin`/`user`/`space_improver` all Space sessions, `console_user`/`assistant_user` own). |
| `volumes:read` | Spaces and/or globals | No | No | List directory entries, preview text files, and download `.tar.gz` archives |

## Access and Space discovery (3 tools)

| Tool | Required scope | Live role | Arguments (`*` required) | Returns |
| --- | --- | --- | --- | --- |
| `get_mcp_access` | `resources:read` | Any catalog `User` or `ServiceAccount` | None (`{}`) | `{ effective_scopes: string[], delegated_access: { scopes, spaces, globals } \| null }` |
| `list_capabilities` | `resources:read` | Space `admin` | `space*`, `packages?: string[]` | `{ stdlib: CapabilityModule[], packages?: PackageCapabilities[] }` |
| `get_space_attention` | `resources:read` | Live principal (each section self-filtered) | `space*` | `{ approvals: [{ id, session, agent, approver, expires_at }], connections: [{ id, integration, agents, can_act }], invalid_resources: [{ kind, name, reason, can_act }] }` |

`get_space_attention` strips question text, approval arguments, and reason prose from `approvals` so `resources:read` does not expose transcript details.

## Resource catalog (9 tools)

| Tool | Required scope | Live role | Arguments (`*` required) | Returns |
| --- | --- | --- | --- | --- |
| `list_resource_kinds` | `resources:read` | Any authenticated caller | None (`{}`) | `{ kinds: [{ kind, placement: "Global" \| "InSpace" }] }` |
| `describe_resource_kind` | `resources:read` | Any authenticated caller | `kind*` | `{ kind, schema, examples, instructions }` |
| `list_resources` | `resources:read` | List permission on kind (or Space `admin`/`user` for `granted_to`) | `kind*`, `space?`, `granted_to?`, `after?`, `limit?` (1 to 500, default `100`) | `{ items: Document[], next_after: string \| null }` (secrets redacted, infra secrets excluded) |
| `get_resource` | `resources:read` | Get permission on kind (or Space `admin`/`user` for `granted_to`) | `kind*`, `name*`, `space?`, `revision?`, `granted_to?` (`revision` and `granted_to` are mutually exclusive) | Single `Document` JSON object (secrets redacted to `value_set: true`) |
| `list_resource_revisions` | `resources:read` | Get permission on kind | `kind*`, `name*`, `space?` (`granted_to` rejected) | `{ revisions: string[], active?: string }` |
| `get_resource_revision` | `resources:read` | Get permission on kind | `kind*`, `name*`, `revision*`, `space?` | Immutable `Document` at that revision (readable even after deletion) |
| `dry_run_resources` | `resources:apply` (+ OAuth `access:manage` for access kinds) | Create/update role for each kind | `documents*` (JSON object, JSON array, or YAML stream string) | `{ outcomes: DocumentOutcome[], agents?: ChangedValidity[], permission_findings?: PermissionFinding[] }` (`agents` and `permission_findings` omitted when empty) |
| `apply_resources` | `resources:apply` (+ OAuth `access:manage` for access kinds) | Create/update role for each kind | `documents*` (include `status.revision` for conditional edits or `"0"` for create-only) | `{ items: DocumentOutcome[] }` (per-document outcomes, non-atomic). Unchanged documents return `changed: false` without a new revision. |
| `delete_resource` | `resources:delete` (+ OAuth `access:manage` for access kinds) | Delete permission on kind (operator/system resources refused) | `kind*`, `name*`, `space?` (`granted_to` rejected) | `{ deleted: true }` (`Space` deletion is unconditionally refused) |

Editing an existing `Space` requires both global `resources:apply` and selection of that Space in the OAuth grant. Creating a new `Space` requires global `resources:apply` with `status.revision` omitted or `"0"` and does not widen the current grant to include the new Space.

`apply_resources` returns per-document results under `items`. For the preview from `dry_run_resources`, read `outcomes` instead.

## Learner proposals (4 tools)

Approval sets the decision to `accepted`. Denial sets it to `rejected`. After approval, check application progress with `get_proposal`.

| Tool | Required scope | Live role | Arguments (`*` required) | Returns |
| --- | --- | --- | --- | --- |
| `list_proposals` | `proposals:read` | Space `admin` or `user` | `space*`, `state?` (`pending`, `accepted`, `rejected`, `expired`, `abandoned`), `target?` (`"Kind/name"`) | `{ items: ProposalSummary[] }` |
| `get_proposal` | `proposals:read` | Space `admin` or `user` | `space*`, `name*` | Full `ProposalDetail` (`state`, `rationale`, `confidence`, `proposed_in_session`, `application_order`, `documents: [{ expected_revision, before, after }]`, `review?`) |
| `approve_proposal` | `proposals:decide` **and** `resources:apply` (+ `access:manage` if any doc changes access) | Space `admin` | `space*`, `name*` | `{ decision: "accepted", decided_by, decided_at, application: { progress, steps } }` (poll `get_proposal` for step progress) |
| `deny_proposal` | `proposals:decide` | Space `admin` | `space*`, `name*`, `reason*` (non-blank) | `{ decision: "rejected", decided_by, decided_at, reason }` |

## Delegated `useChat` sessions (4 tools)

All four tools require an explicit OAuth `sessions:chat` grant (`sma_` API tokens are refused) and live session-open authority (**Space admin**, **Space user**, or **Assistant user**).

| Tool | Required scope | Arguments (`*` required) | Returns and limits |
| --- | --- | --- | --- |
| `list_chat_channels` | `sessions:chat` | `space*` | `{ items: [{ channel, agent }] }` (`use_chat` channels only) |
| `open_session` | `sessions:chat` | `space*`, `channel*`, `agent?`, `variables?` | `{ id: string }`. Never returns a `sct_` token. Not idempotent. Cannot supply `secrets` (agents requiring `session` secrets fail). |
| `send_message` | `sessions:chat` | `space*`, `session*`, `message_id*`, `text*` (non-blank) | `{ session, message_id, outcome: "turn" \| "answered_question" }`. Opener-only on `useChat` sessions. Text only (no uploads or images). |
| `close_chat_session` | `sessions:chat` | `space*`, `session*` | `{ closed: true }`. Only succeeds between turns (`turn_running` if active). |

## API triggers and starts (3 tools)

| Tool | Required scope | Live role | Arguments (`*` required) | Returns and limits |
| --- | --- | --- | --- | --- |
| `start_api_run` | `triggers:run-api` | Space `trigger_runner` | `space*`, `trigger*`, `idempotency_key*`, `variables?` | `{ session: string, created: boolean }`. Cannot supply `session` secrets. Exact `inputs` match required. |
| `get_api_run_status` | `resources:read` | Space `admin`, `user`, or `trigger_runner` | `space*`, `trigger*`, `session*` | `{ state: "running" \| "succeeded" \| "inconclusive" \| "failed" \| "cancelled", pending_questions: number }` (omits `result`/`answer`/`reason` prose) |
| `get_trigger_starts` | `resources:read` | Space `admin`, `user`, or `trigger_runner` | `space*`, `triggers*` (1 to 50 distinct trigger names) | `{ webhooks_visible: boolean, items: [{ trigger, latest: { recorded_at, source, outcome } \| null }] }` |

## Sessions, transcripts, and executions (5 tools)

| Tool | Required scope | Live role | Arguments (`*` required) | Returns and limits |
| --- | --- | --- | --- | --- |
| `list_sessions` (unfiltered) | `resources:read` | Space `admin`/`user`/`space_improver` (all Space sessions) or `console_user`/`assistant_user` (own sessions only) | `space*`, optional `agent`, `agent_revision`, `learner`, `failed`, `waits_on_caller`, `channel`, `trigger`, `opened_by`, `status` (`open` \| `closed`), `created_from`, `created_before`, `before`, `limit` (1 to 500, default `100`) | `{ items: SessionSummaryMetadata[], has_more: boolean, next_before: string \| null }` (strips `failure_reason`, `run` prose, and assessment `reasons`) |
| `list_sessions` (with `function` filter) | `resources:read` **and** `transcripts:read` | Live session-read **and** per-session transcript-read checks: Space `admin`/`space_improver` see all matching Space sessions. Space `user`, `console_user`, and `assistant_user` see only matching sessions they opened | Same arguments as above with `function` set | Same shape, filtered to matching sessions the caller has live transcript-read rights to inspect (a Space `user` will not see other openers' sessions) |
| `get_session` | `resources:read` | Space `admin`/`user`/`space_improver` (all Space sessions) or `console_user`/`assistant_user` (own sessions only) | `session*` | `SessionDetailMetadata` (pins, counters, cost, `pending_approvals`, `cleanup`, omitting `variables`, `failure_reason`, `run` prose, `can_stop`, `can_continue`) |
| `get_session_totals` | `resources:read` | Same as unfiltered `list_sessions` | `space*`, `created_from*`, `created_before*` (max 92-day span), `group_by*` (`agent`, `agent_revision`, `origin`, `day`), `agent?` | `{ items: SessionTotal[] }` (counts, close reasons, cost totals, assessments, approvals) |
| `read_transcript` | `transcripts:read` | Space `admin`/`space_improver` (all Space sessions) or session opener with `user`/`console_user`/`assistant_user` (own sessions only) | `session*`, paginated mode (`after_sequence?`, `limit?` 1 to 500, 512 KiB page cap) or chunk mode (`sequence`, `offset?`, 192 KiB base64 JSON chunks) | Paginated: `{ entries, next_after_sequence, oversized_entry_sequence, has_more }`. Chunk: `{ sequence, encoding: "base64", mime_type: "application/json", data, next_offset }` |
| `list_code_executions` | `transcripts:read` | Live session-read check: Space `admin`/`user`/`space_improver` (all Space sessions) or `console_user`/`assistant_user` (own sessions only) | `session*` | `{ items: [{ turn, request, attempt, revision, status: { state, reason? }, can_resume }] }` |

OAuth scopes and live Space roles are evaluated independently on these five tools. A **Space user** with `resources:read` and `transcripts:read` can inspect another opener's unfiltered session metadata (`list_sessions`, `get_session`) and execution list (`list_code_executions`) in the Space, but sees only their own matching sessions when calling `list_sessions` with `function` and gets `forbidden` from `read_transcript` on sessions they did not open. **Console user** and **Assistant user** accounts can inspect only their own sessions across all five tools.

## Volumes (3 tools)

| Tool | Required scope | Live role | Arguments (`*` required) | Returns and limits |
| --- | --- | --- | --- | --- |
| `list_volume_files` | `volumes:read` | Volume reader (Space `admin`/`user` for Space or `granted_to`, Workspace `admin`/`read_only` for direct global) | `kind*` (`Volume` or `GlobalVolume`), `name*`, `space?`, `granted_to?`, `path?`, `after?`, `limit?` (1 to 500, default `100`) | `{ entries: [{ name, kind, size, modified_at }], next_after, writable }` |
| `read_volume_file` | `volumes:read` | Same as `list_volume_files` | `kind*`, `name*`, `path*`, `space?`, `granted_to?` | `{ text: string \| null, size, truncated, version }` (`text` is `null` for binary files, 256 KiB preview cap) |
| `download_volume` | `volumes:read` | Same as `list_volume_files` (rechecked per chunk) | Initial `kind`, `name`, `space?`, `granted_to?`. Continuation `cursor` (single-use, owner-bound, 10-minute TTL) | `{ filename, size, mime_type: "application/gzip", encoding: "base64", data, next_cursor }` (192 KiB raw chunks, max 16 concurrent downloads node-wide) |

## Example tool call

To check what the current token can access, send this JSON-RPC request to `/mcp` after initialization.

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "tools/call",
  "params": { "name": "get_mcp_access", "arguments": {} }
}
```

For a read-only OAuth grant to the `support` Space, the response's `result.structuredContent` can look like this.

```json
{
  "effective_scopes": ["resources:read"],
  "delegated_access": {
    "scopes": ["resources:read"],
    "spaces": ["support"],
    "globals": false
  }
}
```

## Response and error fixtures

`apply_resources` and `dry_run_resources` distinguish changed applies, unchanged applies (`changed: false`), rejected documents, empty dry runs, JSON-RPC invalid-parameter errors, and structured domain tool errors:

```json title="apply_resources: changed, unchanged, and rejected outcomes"
{
  "items": [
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
}
```

```json title="dry_run_resources: empty dry run (agents and permission_findings omitted)"
{
  "outcomes": []
}
```

```json title="Deserialization failure: unknown field or wrong JSON type (JSON-RPC invalid_params)"
{
  "jsonrpc": "2.0",
  "id": 7,
  "error": {
    "code": -32602,
    "message": "unknown field `unknown_arg`"
  }
}
```

```json title="Missing required semantic argument (tool-level invalid error)"
{
  "isError": true,
  "structuredContent": {
    "code": "invalid",
    "message": "kind required",
    "path": null
  }
}
```

```json title="Authorization or domain tool error (isError: true, nullable path)"
{
  "isError": true,
  "structuredContent": {
    "code": "forbidden",
    "message": "not authorized for this space",
    "path": null
  }
}
```

## Common error codes

| Group | Codes |
| --- | --- |
| General | `invalid`, `unauthorized`, `forbidden`, `not_found`, `unavailable` |
| Proposals | `missing_proposal`, `not_pending`, `empty_denial_reason` |
| Concurrency and sessions | `changed_since_read`, `turn_running`, `turn_in_progress`, `already_closed`, `session_closed`, `message_conflict` |
| API triggers | `not_an_api_trigger`, `trigger_disabled`, `input_missing`, `input_unexpected`, `prompt_unrenderable`, `idempotency_key_reused`, `run_overlapped` |
| Volumes | `volume_files` |
