---
title: "Workspace MCP tools reference"
description: "Complete v0.1.54 reference for all 31 Workspace MCP tools, 10 OAuth 2.1 scopes, role requirements, arguments, return payloads, and error codes."
slug: agents/reference/workspace-mcp
docType: reference
product: agents
sidebar:
  label: "Workspace MCP tools"
  order: 12
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "ba7beb53e94a15ec795eb5fe4888f8fcf2686d27b33f79f4b4cd692413462576"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

Workspace MCP exposes 31 tools over stateless Streamable HTTP JSON at `/mcp` (`https://agents.submilli.ai/w/<workspace>/mcp` on hosted cloud). Tool schemas reject unknown arguments (`additionalProperties: false`). Non-object tool outputs (arrays) are returned wrapped in `{"items": [...]}`. Tool errors return `isError: true` with `{"code": string, "message": string, "path"?: string}`.

For client setup in Codex, Claude Code, and Cursor, see [Connect Codex, Claude Code, or Cursor over Workspace MCP](/docs/agents/workspace-mcp/).

## OAuth 2.1 scopes and discovery

- Discovery metadata lives at `GET /.well-known/oauth-protected-resource/w/<workspace>/mcp` and `GET /.well-known/oauth-authorization-server/w/<workspace>` (or without `/w/<workspace>` on single-tenant hosts).
- Authorization server routes are `/oauth/register`, `/oauth/authorize`, `/oauth/approve`, `/oauth/token`, `/oauth/revoke`, and `/oauth/jwks` (legacy `/mcp/oauth/*` aliases remain active).
- Consent requests expire after 10 minutes, authorization codes last 5 minutes (single-use), Ed25519 `at+jwt` access tokens (`aud = {issuer}/mcp`) last up to 15 minutes, refresh tokens rotate on use (reuse revokes the grant), and application grants last 30 days.
- `tools/list` advertises only tools whose required scopes are present in the caller's effective scopes (intersection of OAuth grant and live roles).

| Scope | Target | Default ticked on consent | OAuth grant required (`sma_` refused) | Purpose |
| --- | --- | --- | --- | --- |
| `resources:read` | Spaces and/or globals | Always granted | No | Read resource schemas, active/historical revisions, session metadata, totals, trigger starts, and space attention |
| `resources:apply` | Spaces and/or globals | Yes (configurable) | No | Dry-run and apply resource documents (also required alongside `proposals:decide` for `approve_proposal`) |
| `resources:delete` | Spaces and/or globals | No | No | Delete eligible resources (never deletes a `Space`) |
| `access:manage` | Spaces and/or globals | No | **Yes** | Combined with `resources:apply` or `resources:delete` to change `User`, `Group`, `ServiceAccount`, `ClusterRoleBinding`, or `SpaceRoleBinding` |
| `proposals:read` | Spaces only | No | No | List learner proposals and inspect before/after diffs |
| `proposals:decide` | Spaces only | No | No | Deny proposals with feedback, and (with `resources:apply`) approve proposals |
| `triggers:run-api` | Spaces only | No | No | Start API triggers with declared `variables` and `idempotency_key` |
| `sessions:chat` | Spaces only | No | **Yes** | Discover `useChat` channels, open sessions, send text messages, and close them as opener |
| `transcripts:read` | Spaces (global consent covers all Spaces) | Yes (configurable) | No | Read paginated transcripts, filter `list_sessions` by `function`, and list code executions |
| `volumes:read` | Spaces and/or globals | No | No | List directory entries, preview text files, and download `.tar.gz` archives |

## Access and space discovery (3 tools)

| Tool | Required scope | Live role | Arguments (`*` required) | Returns |
| --- | --- | --- | --- | --- |
| `get_mcp_access` | `resources:read` | Any catalog `User` or `ServiceAccount` | None (`{}`) | `{ effective_scopes: string[], delegated_access: { scopes, spaces, globals } \| null }` |
| `list_capabilities` | `resources:read` | Space `admin` | `space*`, `packages?: string[]` | `{ stdlib: CapabilityModule[], packages?: PackageCapabilities[] }` |
| `get_space_attention` | `resources:read` | Live principal (each section self-filtered) | `space*` | `{ approvals: [{ id, session, agent, approver, expires_at }], connections: [{ id, integration, agents, can_act }], invalid_resources: [{ kind, name, reason, can_act }] }` |

`get_space_attention` strips question text, approval arguments, and reason prose from `approvals` so `resources:read` does not expose transcript details.

## Resource catalog (9 tools)

| Tool | Required scope | Live role | Arguments (`*` required) | Returns |
| --- | --- | --- | --- | --- |
| `list_resource_kinds` | `resources:read` | Any authenticated caller | None (`{}`) | `{ kinds: [{ kind, placement: "Global" \| "InSpace" }] }` (27 entries) |
| `describe_resource_kind` | `resources:read` | Any authenticated caller | `kind*` | `{ kind, schema, examples, instructions }` |
| `list_resources` | `resources:read` | List permission on kind (or Space `admin`/`user` for `granted_to`) | `kind*`, `space?`, `granted_to?`, `after?`, `limit?` (1 to 500, default `100`) | `{ items: Document[], next_after: string \| null }` (secrets redacted, infra secrets excluded) |
| `get_resource` | `resources:read` | Get permission on kind (or Space `admin`/`user` for `granted_to`) | `kind*`, `name*`, `space?`, `revision?`, `granted_to?` (`revision` and `granted_to` are mutually exclusive) | Single `Document` JSON object (secrets redacted to `value_set: true`) |
| `list_resource_revisions` | `resources:read` | Get permission on kind | `kind*`, `name*`, `space?` (`granted_to` rejected) | `{ revisions: string[], active?: string }` |
| `get_resource_revision` | `resources:read` | Get permission on kind | `kind*`, `name*`, `revision*`, `space?` | Immutable `Document` at that revision (readable even after deletion) |
| `dry_run_resources` | `resources:apply` (+ OAuth `access:manage` for access kinds) | Create/update role for each kind | `documents*` (JSON object, JSON array, or YAML stream string) | `{ outcomes: DocumentOutcome[], agents?: ChangedValidity[], permission_findings?: PermissionFinding[] }` |
| `apply_resources` | `resources:apply` (+ OAuth `access:manage` for access kinds) | Create/update role for each kind | `documents*` (include `status.revision` for conditional edits or `"0"` for create-only) | `{ items: DocumentOutcome[] }` (per-document outcomes, not atomic) |
| `delete_resource` | `resources:delete` (+ OAuth `access:manage` for access kinds) | Delete permission on kind (operator/system resources refused) | `kind*`, `name*`, `space?` (`granted_to` rejected) | `{ deleted: true }` (`Space` deletion is unconditionally refused) |

Editing an existing `Space` requires both global `resources:apply` and selection of that Space in the OAuth grant. Creating a new `Space` requires global `resources:apply` with `status.revision` omitted or `"0"` and does not widen the current grant to include the new Space.

## Learner proposals (4 tools)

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
| `list_sessions` | `resources:read` (plus `transcripts:read` if `function` filter is set) | Space `admin`/`user`/`space_improver` (all) or `console_user`/`assistant_user` (own) | `space*`, optional `agent`, `agent_revision`, `function`, `learner`, `failed`, `waits_on_caller`, `channel`, `trigger`, `opened_by`, `status` (`open` \| `closed`), `created_from`, `created_before`, `before`, `limit` (1 to 500, default `100`) | `{ items: SessionSummaryMetadata[], has_more: boolean, next_before: string \| null }` (strips `failure_reason`, `run` prose, and assessment `reasons`) |
| `get_session` | `resources:read` | Space `admin`/`user`/`space_improver` (all) or `console_user`/`assistant_user` (own) | `session*` | `SessionDetailMetadata` (pins, counters, cost, `pending_approvals`, `cleanup`, omitting `variables`, `failure_reason`, `run` prose, `can_stop`, `can_continue`) |
| `get_session_totals` | `resources:read` | Same as `list_sessions` | `space*`, `created_from*`, `created_before*` (max 92-day span), `group_by*` (`agent`, `agent_revision`, `origin`, `day`), `agent?` | `{ items: SessionTotal[] }` (counts, close reasons, cost totals, assessments, approvals) |
| `read_transcript` | `transcripts:read` | Space `admin`/`space_improver` (all) or opener (own) | `session*`, paginated mode (`after_sequence?`, `limit?` 1 to 500, 512 KiB page cap) or chunk mode (`sequence`, `offset?`, 192 KiB base64 JSON chunks) | Paginated: `{ entries, next_after_sequence, oversized_entry_sequence, has_more }`. Chunk: `{ sequence, encoding: "base64", mime_type: "application/json", data, next_offset }` |
| `list_code_executions` | `transcripts:read` | Space `admin`/`user`/`space_improver` (all) or `console_user`/`assistant_user` (own) | `session*` | `{ items: [{ turn, request, attempt, revision, status: { state, reason? }, can_resume }] }` |

## Volumes (3 tools)

| Tool | Required scope | Live role | Arguments (`*` required) | Returns and limits |
| --- | --- | --- | --- | --- |
| `list_volume_files` | `volumes:read` | Volume reader (Space `admin`/`user` for Space or `granted_to`, cluster `admin`/`read_only` for direct global) | `kind*` (`Volume` or `GlobalVolume`), `name*`, `space?`, `granted_to?`, `path?`, `after?`, `limit?` (1 to 500, default `100`) | `{ entries: [{ name, kind, size, modified_at }], next_after, writable }` |
| `read_volume_file` | `volumes:read` | Same as `list_volume_files` | `kind*`, `name*`, `path*`, `space?`, `granted_to?` | `{ text: string \| null, size, truncated, version }` (`text` is `null` for binary files, 256 KiB preview cap) |
| `download_volume` | `volumes:read` | Same as `list_volume_files` (rechecked per chunk) | Initial `kind`, `name`, `space?`, `granted_to?`. Continuation `cursor` (single-use, owner-bound, 10-minute TTL) | `{ filename, size, mime_type: "application/gzip", encoding: "base64", data, next_cursor }` (192 KiB raw chunks, max 16 concurrent downloads node-wide) |

## Common error codes

| Group | Codes |
| --- | --- |
| General | `invalid`, `unauthorized`, `forbidden`, `not_found`, `unavailable` |
| Proposals | `missing_proposal`, `not_pending`, `empty_denial_reason` |
| Concurrency and sessions | `changed_since_read`, `turn_running`, `turn_in_progress`, `already_closed`, `session_closed`, `message_conflict` |
| API triggers | `not_an_api_trigger`, `trigger_disabled`, `input_missing`, `input_unexpected`, `prompt_unrenderable`, `idempotency_key_reused`, `run_overlapped` |
| Volumes | `volume_files` |
