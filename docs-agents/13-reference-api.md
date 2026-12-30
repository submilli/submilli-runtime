---
title: "HTTP API reference"
description: "Reference for Submilli Agents HTTP endpoints, authentication credentials, API triggers, useChat streaming, approvals, proposals, assistant routes, and OAuth 2.1 URLs."
slug: agents/reference/api
docType: reference
product: agents
sidebar:
  label: "HTTP API"
  order: 13
---

Use the HTTP API to manage workspace resources, run agents, and review sessions. Each route below lists the credentials it accepts.

Machine-readable references:

- [OpenAPI description](https://submilli.ai/openapi.json) (`https://submilli.ai/openapi.json`) for generating clients and checking request shapes.
- [Authentication guide for agents](https://submilli.ai/auth.md) (`https://submilli.ai/auth.md`) for choosing and obtaining a credential.

To inspect your roles, set `WORKSPACE_URL` to the workspace base URL without a trailing slash and use a valid OIDC ID token in `ID_TOKEN`.

```sh
curl --fail --header "Authorization: Bearer ${ID_TOKEN}" "${WORKSPACE_URL}/v1/auth/me"
```

## Base URLs

- **Workspace API, OAuth, MCP, and health routes** (`/v1/*`, `/oauth/*`, `/mcp`, `/healthz`, `/readyz`): on hosted Submilli Agents, prepend `https://agents.submilli.ai/w/<workspace>` (for example `https://agents.submilli.ai/w/pied-piper/v1/documents`). On single-tenant deployments, use `public_url` directly.
- **Hosted OAuth 2.1 discovery (`.well-known`)**: the `.well-known` prefix sits at the origin root before `/w/<workspace>`:
  - `GET https://agents.submilli.ai/.well-known/oauth-authorization-server/w/<workspace>`
  - `GET https://agents.submilli.ai/.well-known/oauth-protected-resource/w/<workspace>/v1`
  - `GET https://agents.submilli.ai/.well-known/oauth-protected-resource/w/<workspace>/mcp`
  Single-tenant hosts omit `/w/<workspace>`.
- **Shared origin-root browser callbacks (hosted Submilli Agents):** `/v1/auth/callback` and `/v1/oauth/callback` sit at the shared origin root (`https://agents.submilli.ai/v1/auth/callback` and `https://agents.submilli.ai/v1/oauth/callback`), where the workspace gateway routes each callback using the workspace prefix in `state` (returning `400` if absent). On single-tenant deployments, both sit directly under `public_url`.

## Authentication and error responses

Endpoints accept one of five credential classes:

| Auth class | Accepted credentials |
| --- | --- |
| `Principal` | `Authorization: Bearer <OIDC ID token>`, `Authorization: Bearer sma_<service-account-token>`, inbound OAuth 2.1 REST token (`Authorization: Bearer <at+jwt>` with `aud = {issuer}/v1` and `scope = api`, rejected on DirectUser console routes (`/v1/console/agents`, `/v1/console/sessions`, `/v1/console/sessions/{id}/chat`), `/v1/connections*`, `/oauth/*`, and `/mcp`), or browser session cookies (`submilli_id` and `submilli_refresh`, enforcing `Origin` on non-safe methods). Rejects `sct_` chat tokens with `401`. |
| `ChatToken` | `Authorization: Bearer sct_<jwt>` returned by `POST /v1/sessions` or `POST /v1/sessions/{id}/chat-token`. |
| `DirectUser` | Browser session cookies or external OIDC ID token for a workspace `User` (rejects service accounts and `at+jwt`). |
| `MCP` | `Authorization: Bearer sma_<token>` or MCP OAuth `at+jwt` (`aud = {issuer}/mcp`). |
| `Signed URL / Webhook` | Query-signed object link, Slack consent token, Linear HMAC webhook signature, or Google-signed OIDC identity token (Pub/Sub). |

Error responses vary by surface:

- **REST `/v1/*` routes:** JSON `{"code": string, "message": string, "path"?: string}` with HTTP `400` (invalid), `401` (unauthenticated), `403` (forbidden), `404` (not found), `409` (conflict), `413` (payload too large, such as `size_mismatch` on object uploads), `500` (internal failure, such as `unavailable` when a download link cannot be built), or `503` (unavailable).
- **Multi-tenant workspace gateway:** When a workspace cannot be reached or is restarting behind the hosted `nginx` gateway, non-HTML API clients receive plain-text `503` (with `Retry-After: 5`) or `504` (`text/plain`), while browser requests receive an HTML restarting page (`503`), a `302` redirect to `/?unreachable=<workspace>`, or a plain-text `504` on upstream timeout.
- **Workspace MCP (`/mcp`):** HTTP authentication and origin errors return `{"error": string}` with `Cache-Control: no-store`. Unknown fields and incorrectly typed JSON arguments fail deserialization with JSON-RPC `invalid_params` (`-32602`), while missing required semantic arguments (`code: "invalid"`) and domain or authorization failures return `isError: true` with `{"code": string, "message": string, "path": string | null}`.
- **Inbound OAuth 2.1 (`/oauth/*`):** Protocol errors on JSON endpoints (`/oauth/register`, `/oauth/token`, and discovery routes) return OAuth 2.1 error objects (`{"error": string, "error_description"?: string}`), while internal backend failures on OAuth routes return the standard REST error shape (`{"code": string, "message": string, "path"?: string}`). Browser consent routes (`/oauth/authorize`, `/oauth/approve`) and `/oauth/revoke` can return HTML responses, redirects, or an empty `200` per RFC 7009.

## Health and readiness

| Method | Path | Auth | Behavior |
| --- | --- | --- | --- |
| `GET` | `/healthz` | None | Process liveness (`200 ok\n`) |
| `GET` | `/readyz` | None | Checks database connectivity with 2-second timeout (`200 ok\n` or `503 not ready\n`) |

## Documents and resource catalog

| Method | Path | Auth | Request / Response |
| --- | --- | --- | --- |
| `POST` | `/v1/documents` | Principal | Query `?dry_run=true` (default `false`). Body (8 MiB max): multi-document YAML stream or JSON `{"documents": Document[], "atomic"?: bool, "skill_repositories"?: Record<string, string>}`. Returns `DocumentOutcome[]` when applying (unchanged docs return `changed: false` without creating a new revision), or `{ outcomes, agents?, permission_findings? }` when `dry_run=true` (`agents` and `permission_findings` omitted when empty). |
| `GET` | `/v1/resources/{kind}` | Principal | Query `?include_infrastructure=true` includes infrastructure secret types (`oauth_client_secret`, `webhook_signing_secret`). Lists global `Document[]` (secrets redacted). |
| `GET` / `DELETE` | `/v1/resources/{kind}/{name}` | Principal | Reads `Document` or deletes (`204`). |
| `GET` | `/v1/resources/{kind}/{name}/revisions` | Principal | Lists `{ revisions: string[], active?: string }`. |
| `GET` | `/v1/resources/{kind}/{name}/revisions/{revision}` | Principal | Reads immutable `Document` at `revision`. |
| `GET` | `/v1/spaces/{space}/resources/{kind}` | Principal | Query `?include_infrastructure=true` includes infrastructure secret types (`callback_signing_secret`, `slack_app_token`). Lists Space `Document[]`. |
| `GET` / `DELETE` | `/v1/spaces/{space}/resources/{kind}/{name}` | Principal | Reads or deletes (`204`) a Space resource. |
| `GET` | `/v1/spaces/{space}/resources/{kind}/{name}/revisions` | Principal | Lists Space resource revisions. |
| `GET` | `/v1/spaces/{space}/resources/{kind}/{name}/revisions/{revision}` | Principal | Reads immutable Space `Document` at `revision`. |
| `GET` | `/v1/spaces/{space}` | Principal | Reads the Space grant document (`kind: Space`). |
| `GET` | `/v1/spaces/{space}/granted-resources/{kind}` | Principal | Lists global resources granted to `{space}` (`webhooks`, `oauth-providers`, `models`, `embedding-models`, `packages`, `mcp-servers`, `global-secrets`, `global-volumes`). |
| `GET` | `/v1/spaces/{space}/granted-resources/{kind}/{name}` | Principal | Reads one granted global resource. |
| `GET` | `/v1/spaces/{space}/capabilities` | Principal (**Space admin**) | Optional query `?packages=pkg1,pkg2`. Lists runtime stdlib and Space Package Capabilities. |
| `GET` | `/v1/spaces/{space}/attention` | Principal | Returns pending approvals, OAuth connection prompts, and invalid resources visible to caller. |
| `GET` | `/v1/spaces/{space}/agent-activity` | Principal | Required query `?agents=["a1","a2"]` (JSON array of 1 to 50 agent names). Returns latest visible session activity per agent in `{space}`. |
| `GET` | `/v1/agent-defaults` | Principal | Default agent execution limits and default model preference list. |

## Triggers and API-trigger runs

| Method | Path | Auth | Request / Response |
| --- | --- | --- | --- |
| `POST` | `/v1/spaces/{space}/triggers/{name}/run` | Principal (**Space admin**, `triggers: create`) | Fires a schedule trigger immediately (`201 {"session": "..."}`). `trigger_runner` alone does not permit this route. |
| `POST` | `/v1/spaces/{space}/triggers/{name}/runs` | Principal (`trigger_runner`) | Starts an API trigger run. Requires header `Idempotency-Key: <key>`. Body: `{"variables": Record<string, string>, "secrets"?: Record<string, string>}` (caller must supply every name in `spec.api.inputs` and every bound `session` secret). Returns `201` (new) or `200` (idempotent match) `{"session": "..."}`. Request secret names are validated before replay lookup (malformed secret names fail with `400`). Once validated, replaying an existing `Idempotency-Key` with the same caller and matching `variables` returns the original session before sealing or processing any replacement `secrets`. `409` on `idempotency_key_reused`, `not_an_api_trigger`, or `run_overlapped`. |
| `GET` | `/v1/spaces/{space}/triggers/{name}/runs/{session}` | Principal | Polls API run status: `{ state: "running" }`, `{ state: "succeeded", result }`, `{ state: "inconclusive", answer }`, `{ state: "failed", reason }`, or `{ state: "cancelled" }`, plus `questions: Approval[]` containing pending explicit `submilli:human` questions only. |
| `GET` | `/v1/spaces/{space}/triggers/{name}/ticks` | Principal | Lists recorded schedule ticks (latest first). |
| `GET` | `/v1/spaces/{space}/trigger-starts` | Principal | Query `?triggers=["t1","t2"]`. Latest start status per trigger (`webhooks_visible`, `items`). |

:::note[Check for permission approvals]
A run waiting on a permission approval still reports `state: "running"` with `questions: []`. List `GET /v1/approvals?space=...&status=pending`, follow `next_cursor`, and match `session` to the run.
:::

## Sessions, `useChat`, Console chat, and executions

| Method | Path | Auth | Request / Response |
| --- | --- | --- | --- |
| `POST` | `/v1/sessions` | Principal | Opens a `useChat` session. Body: `{ space, channel, agent?, variables?, time_zone?, chat_token_expires_in_hours?, secrets? }`. Returns `201 { id, chat_token: { token: "sct_...", expires_at? } }`. |
| `POST` | `/v1/sessions/{id}/chat-token` | Principal (opener) | Rotates `sct_` token. Optional body `{ expires_in_hours?: u32 }`. Returns `201 ChatToken`. |
| `POST` | `/v1/sessions/{id}/chat` | ChatToken (`sct_`) | Sends a `useChat` user message (body `{ id, message: { id, role: "user", parts } }`). Streams SSE with `x-vercel-ai-ui-message-stream: v1` (`start`, `start-step`, `text-start`, `text-delta`, `text-end`, `finish-step`, `finish`, `error`, `data-auth-required`, `data-auth-connected`, `data-approval`, `data-question`, `data-interaction`, ending with `data: [DONE]`). |
| `GET` | `/v1/sessions/{id}/messages` | Principal or ChatToken | Returns `UiMessage[]` history. |
| `GET` | `/v1/sessions/{id}/messages/{message}/images/{position}` | Principal or ChatToken | Returns raw inline image bytes. |
| `GET` | `/v1/console/agents` | DirectUser | Accessible Console channels. |
| `GET` / `POST` | `/v1/console/sessions` | DirectUser | Lists caller's Console sessions (`?before=&limit=`) or opens one (`{ space, channel, variables?, time_zone?, secrets? }` -> `201 {"id"}`). |
| `POST` | `/v1/console/sessions/{id}/chat` | DirectUser (opener) | Same Vercel AI SDK v1 SSE stream as `/v1/sessions/{id}/chat`. |
| `POST` | `/v1/console/sessions/{id}/assessments` | Principal | Records `{ verdict: "pass" \| "fail" \| "unknown", reasons?: string }`. |
| `POST` | `/v1/sessions/{id}/assessments` | ChatToken | Records session assessment via `sct_` token. |
| `GET` | `/v1/spaces/{space}/sessions` | Principal | Lists `SessionSummary[]` with `X-Has-More` header. Supports `agent`, `agent_revision`, `function`, `learner`, `failed`, `waits_on_caller`, `channel`, `trigger`, `opened_by`, `status`, `created_from`, `created_before`, `before`, `limit` (1 to 500). |
| `GET` | `/v1/spaces/{space}/sessions/totals` | Principal | Aggregated `SessionTotal[]` for `created_from`, `created_before` (max 92 days), `group_by` (`agent`, `agent_revision`, `origin`, `day`), optional `agent`. |
| `GET` / `DELETE` | `/v1/sessions/{id}` | Principal | Reads `SessionDetail` or deletes a closed session (`204`). |
| `GET` | `/v1/sessions/{id}/transcript` | Principal | Returns full `TranscriptEntry[]`. |
| `POST` | `/v1/sessions/{id}/close` | Principal | Closes an open session between turns (`204`). |
| `POST` | `/v1/sessions/{id}/turns/{turn}/cancel` | Principal | Cancels the latest active turn (`204`). |
| `GET` | `/v1/sessions/{id}/executions` | Principal | Lists `CodeExecution[]` attempts and recovery status. |
| `GET` | `/v1/sessions/{id}/executions/{turn}/{request}` | Principal | Reads one `CodeExecution`. |
| `POST` | `/v1/sessions/{id}/executions/{turn}/{request}/resume` | Principal | Resumes a `stuck` execution (`{"revision": u64}` -> `204`). |
| `GET` | `/v1/sessions/{id}/browser` | Principal (transcript read) | Live cloud browser status (`none` or `live` with `may_control`). Requires transcript-read rights on the session. Readers who are neither the session opener nor a **Space admin** see state only (`may_control: false`). |
| `GET` | `/v1/sessions/{id}/browser/live-view` | Principal (transcript read + opener or **Space admin**) | Live cloud browser view URLs (`?refresh=true`, rate-limited to at most once per second per session). Served only to callers who may read the transcript AND are the session opener or a **Space admin** (for trigger runs, both a **Space admin** and the initiating `ServiceAccount` when it holds transcript-read access on that session can control the browser via the API). Other readers receive `403`. Every returned `url` and `pages[].live_view_url` is an interactive connection secret that controls the browser: show it in a frame only, and never store, log, or forward it. |
| `GET` | `/v1/sessions/{id}/interactions` | Principal | Lists session interactions. |
| `POST` | `/v1/sessions/{id}/interactions/{interaction}` | Principal | Responds to a session interaction. |
| `GET` | `/v1/assistant/context` | Principal | Returns Space context summary for **Submilli assistant**. |
| `GET` | `/v1/assistant/status` | Principal | Returns assistant readiness (`ready`, `unconfigured`, `unavailable`, or `forbidden`). |
| `GET` | `/v1/assistant/setup` | Principal | Query `?model=<name>`. Prepares assistant setup documents for the chosen model. |

## External Channel sessions

Use a Principal with an explicit `external_controller` binding on the named Channel.
Only the opener with a current grant can control the session or assess it through
`POST /v1/console/sessions/{id}/assessments`. See [Embed Pi with External Channels](/docs/agents/embedded-pi/).

| Method | Path | Behavior |
| --- | --- | --- |
| `POST` | `/v1/spaces/{space}/channels/{channel}/sessions` | Open with `input: {type, data}`, a nonblank `prompt` or both, plus optional `tools`, `variables` and `secrets`. Returns `session_id`, `sequence` and `entry_decision`. Executes nothing. |
| `GET` | `/v1/sessions/{id}/external` | Inspect pinned context, executions, pending calls, approvals, reports and completion. |
| `POST` | `/v1/sessions/{id}/external/entry` | Invoke the selected entry as the first execution with only `expected_sequence`. Uses the original input and prompt. |
| `POST` | `/v1/sessions/{id}/external/execute` | Submit TypeScript with `code` and `expected_sequence`. |
| `GET` | `/v1/sessions/{id}/external/runs/{execution_id}` | Poll a running or suspended execution. |
| `POST` | `/v1/sessions/{id}/external/runs/{execution_id}/resume` | Submit callback results by call ID. |
| `POST` | `/v1/sessions/{id}/external/reports` | Record a customer activity with `expected_sequence` and `elapsed_ms`. |
| `POST` | `/v1/sessions/{id}/external/finish` | Supply `expected_sequence`, `outcome` (`success`, `failure`, `inconclusive` or `cancelled`) and optional `customer_model_requests`. |

Use a stable `Idempotency-Key` for each open, entry, execute, report and finish operation.
Retry with the same body. Callback replies use the opaque call ID.
For prompt conversion, send `input_type` with `prompt` and omit `input`. If conversion fails,
a compatible Function can be `suggested` for model use. Only `selected` permits entry invocation.
An `unbound` or `incompatible` decision starts no entry.

## Approvals and human questions

| Method | Path | Auth | Request / Response |
| --- | --- | --- | --- |
| `GET` | `/v1/approvals` | Principal | Lists approvals in `?space=...` (optional `status`, `decided_since`, `cursor`, `limit`, default `100` rows per page, follow `next_cursor`). Pending items come first (oldest first), followed by completed items (newest decision first). Permission items include `rule` and omit empty `questions`. Question items include `questions` and omit absent `rule`. |
| `GET` | `/v1/approvals/count` | Principal | Returns `{"count": N}` waiting on caller in `?space=...`. |
| `GET` | `/v1/approvals/{id}` | Principal | Reads one approval or question record (`can_decide`, `can_decide_in_chat`). |
| `POST` | `/v1/approvals/{id}/decision` | Principal | Decides an admin-queue approval or trigger question. Body: `{"decision": "approve"}`, `{"decision": "deny", "reason"?: "..."}`, `{"decision": "answer", "answer": AnswerView}` (1-question form), or `{"decision": "answer", "answers": AnswerView[]}` (1- or N-question form, mutually exclusive with `answer`). `ask-admin` requires a human approver. For queue-routed `to: "human"` API-trigger items, the initiating `trigger_runner` principal (including a `ServiceAccount`) may also decide while it still holds `triggers: run`. |
| `GET` | `/v1/sessions/{id}/approvals` | Principal or ChatToken | Lists approvals and questions for one session. |
| `POST` | `/v1/sessions/{session}/approvals/{id}/decision` | Principal or ChatToken | Decides an inline chat `ask-human` approval or question. |

## Learning, Proposals, Functions, and Memory

| Method | Path | Auth | Request / Response |
| --- | --- | --- | --- |
| `GET` | `/v1/spaces/{space}/proposals` | Principal | Lists `ProposalSummary[]` (optional `state`, `target`). |
| `GET` | `/v1/spaces/{space}/proposals/{name}` | Principal | Reads `ProposalDetail` with before/after documents and acceptance steps. |
| `POST` | `/v1/spaces/{space}/proposals/{name}/approve` | Principal (**Space admin**) | Starts durable proposal acceptance. |
| `POST` | `/v1/spaces/{space}/proposals/{name}/deny` | Principal (**Space admin**) | Denies proposal with required `{"reason": "..."}`. |
| `POST` | `/v1/spaces/{space}/functions/{name}/activate` | Principal (**Space admin**) | Body: `{"revision": "<revision>"}`. Promotes a `trial` or `deprecated` Function to `active`. |
| `POST` | `/v1/spaces/{space}/functions/{name}/deprecate` | Principal (**Space admin**) | Body: `{"revision": "<revision>"}`. Marks a `trial` or `active` Function `deprecated`. |
| `POST` | `/v1/spaces/{space}/learner-setup` | Principal (**Space admin**) | Body: `{"subject": string, "model"?: string, "schedule"?: ScheduleSpec}`. Returns either `{"state": "choose_model", "models": string[]}` or `{"state": "prepared", "documents": Document[]}`. |
| `POST` | `/v1/sessions/{id}/revert-learner-run` | Principal (**Space admin**) | Reverts the latest eligible closed learner run. |
| `GET` | `/v1/spaces/{space}/memories/{memory}/notes` | Principal | Lists notes and overview for a `Memory` (or `.../notes/{id}` for one note). |
| `POST` | `/v1/spaces/{space}/memories/{memory}/commit` | Principal | Commits staged Memory note edits or retirements to the Memory Git repo. |

## Uploads, Volumes, Packages, Skills, Slack, and webhooks

| Method | Path | Auth | Behavior |
| --- | --- | --- | --- |
| `POST` / `GET` | `/v1/sessions/{id}/uploads` | Principal | Requests presigned upload (`{ name, mediaType, size }` -> `201 { upload, link }`) or lists unsent uploads. |
| `POST` | `/v1/sessions/{id}/uploads/{upload}/complete` | Principal | Marks an uploaded object complete. |
| `DELETE` | `/v1/sessions/{id}/uploads/{upload}` | Principal | Cancels an unsent upload. |
| `GET` | `/v1/sessions/{id}/uploads/{upload}/download` | Principal | Redirects (`302`) to a 5-minute signed download URL, or returns `500` (`unavailable`) if the link cannot be built. |
| `PUT` / `GET` | `/v1/objects/{*key}` | Signed URL | Development only. Local-disk object upload/download handler (`PUT` returns `413` `size_mismatch` when the body exceeds the signed size limit). |
| `GET` | `/v1/[spaces/{space}/][granted-]resources/{kind}/{name}/files` | Principal | Lists files and directories in a Volume. |
| `GET` / `PUT` / `DELETE` | `/v1/[spaces/{space}/][granted-]resources/{kind}/{name}/file` | Principal | Reads, writes, or deletes a file in a Volume. |
| `POST` | `/v1/[spaces/{space}/][granted-]resources/{kind}/{name}/upload` | Principal | Uploads a file into a Volume (16 MiB max). |
| `GET` | `/v1/[spaces/{space}/][granted-]resources/{kind}/{name}/download` | Principal | Downloads a Volume archive. |
| `GET` | `/v1/package-sources/{org}/{repo}` | Principal | Optional query `?ref=<tag-or-branch>`. Inspects available Packages in a GitHub repository. |
| `GET` | `/v1/package-sources/{org}/{repo}/tags` | Principal | Lists Git tags in a GitHub repository. |
| `POST` | `/v1/skill-repositories/preview` | Principal | Previews Skills available in a GitHub repository. |
| `POST` | `/v1/skills/import-preview` | Principal | Previews importing a Skill into a Space. |
| `GET` | `/v1/spaces/{space}/skill-repositories` | Principal | Lists Skill repositories granted to `{space}`. |
| `GET` | `/v1/spaces/{space}/skills/{name}/files` | Principal | Lists files inside a Space Skill. |
| `GET` | `/v1/spaces/{space}/skills/{name}/file` | Principal | Reads a file inside a Space Skill. |
| `POST` | `/v1/webhooks/{endpoint}` | Linear HMAC signature or Google OIDC ID token | Inbound webhook receiver (1 MiB max body). Linear webhooks verify the HMAC signature against `webhook_signing_secret`. Google Cloud Pub/Sub pushes verify a Google-signed RS256 OIDC identity token matching `service_account_email` and `audience` and match the push envelope's `subscription` field. |
| `GET` | `/v1/webhooks/{name}/history` | Principal | Recent delivery history for a `Webhook`. |
| `POST` | `/v1/spaces/{space}/slack-directory` | Principal | Looks up Slack channels and users for a Space Slack token. |
| `GET` | `/v1/spaces/{space}/channels/{channel}/slack-status` | Principal | Checks Socket Mode connection status for a Slack channel. |
| `GET` | `/v1/slack/consent` | None (public HTML page) | Serves the static Slack OAuth consent page (`Referrer-Policy: no-referrer`, `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`). No token is validated on `GET`. The page submits the client-side consent token to `POST /v1/slack/consent/action`. |
| `POST` | `/v1/slack/consent/action` | Signed consent token (JSON body) | Body: `{"token": string, "action": "status" \| "connect" \| "cancel" \| "disconnect", "connection"?: string, "state"?: string}`. Verifies the signed consent token and authorizes the Slack principal before running the OAuth consent action. |

## Auth, service-account tokens, OAuth connections, and MCP

| Method | Path | Auth | Behavior |
| --- | --- | --- | --- |
| `GET` | `/v1/auth/configuration` | None | Public OIDC sign-in configuration and client settings for the workspace. |
| `GET` | `/v1/auth/login` | None | Starts browser OIDC sign-in redirect. |
| `GET` | `/v1/auth/callback` (shared origin root on hosted Submilli Agents) | None | Completes browser OIDC sign-in, sets workspace session cookies, and redirects back. On hosted Submilli Agents, served at `https://agents.submilli.ai/v1/auth/callback` (routed by workspace prefix in `state`). |
| `POST` | `/v1/auth/token` | None | Exchanges an authorization code for tokens (`mode: "tokens"`) or browser cookies (`mode: "cookies"`). |
| `POST` | `/v1/auth/refresh` | None / Cookie | Exchanges a refresh token (body or cookie) for a new ID token. |
| `POST` | `/v1/auth/logout` | None / Cookie | Revokes the refresh token at the provider and clears workspace cookies. |
| `GET` | `/v1/auth/me` | Principal | Signed-in principal, roles, and built-in role definitions. |
| `GET` | `/v1/auth/service-account-providers` | Principal | Configured OIDC workload-identity providers for `ServiceAccount` federation. |
| `POST` / `GET` / `DELETE` | `/v1/spaces/{space}/service-accounts/{name}/tokens[/{id}]` | Principal | Issues (`sma_...`), lists, or revokes Space service-account API tokens. |
| `GET` / `DELETE` | `/v1/oauth/connections[/{connection}]` | Principal | Lists or disconnects outbound OAuth connections for agents. |
| `GET` / `POST` | `/v1/[spaces/{space}/]resources/{kind}/{name}/oauth` | Principal | Inspects or initiates shared `oauth_secret` / `mcp_oauth_secret` connection. |
| `GET` | `/v1/sessions/{id}/oauth` | Principal or ChatToken | Lists per-user and per-session outbound OAuth connections for a session. |
| `POST` | `/v1/sessions/{id}/oauth/{connection}/connect` | Principal or ChatToken | Starts a browser OAuth connect flow for `{connection}` inside a session. |
| `DELETE` | `/v1/sessions/{id}/oauth/{connection}` | Principal or ChatToken | Disconnects an outbound OAuth connection from a session. |
| `POST` | `/v1/sessions/{id}/oauth/cancel` | Principal or ChatToken | Cancels a pending outbound OAuth wait in a session. |
| `GET` | `/v1/oauth/providers` | Principal | Lists supported OAuth presets. |
| `POST` | `/v1/mcp-servers/discover-oauth` | Principal (**Workspace admin**) | Discovers OAuth metadata for an outbound `McpServer` endpoint. |
| `GET` | `/v1/oauth/callback` (shared origin root on hosted Submilli Agents) | OAuth state | Browser callback for outbound OAuth connections. On hosted Submilli Agents, served at `https://agents.submilli.ai/v1/oauth/callback` (routed by workspace prefix in `state`). |
| `GET` / `DELETE` | `/v1/connections[/{id}]` | DirectUser | Lists or revokes inbound **Connected applications** (OAuth 2.1 grants for REST API or MCP). |
| `GET` | `/.well-known/oauth-authorization-server[/w/{workspace}]` | Public | Inbound OAuth 2.1 authorization server metadata (RFC 8414). On hosted Submilli Agents, include `/w/{workspace}` after `oauth-authorization-server` at the origin root. |
| `GET` | `/.well-known/oauth-protected-resource[/w/{workspace}]/{v1\|mcp}` | Public | Inbound protected resource metadata for REST API or MCP (RFC 9728). On hosted Submilli Agents, include `/w/{workspace}` between `oauth-protected-resource` and `{v1\|mcp}` at the origin root. |
| `GET` | `/oauth/jwks` | Public | Ed25519 JSON Web Key Set for verifying inbound `at+jwt` tokens. |
| `POST` | `/oauth/register` | Public | Dynamic Client Registration for inbound OAuth 2.1 clients (RFC 7591). |
| `GET` | `/oauth/authorize` | DirectUser | Starts the browser OAuth 2.1 PKCE consent flow. |
| `POST` | `/oauth/approve` | DirectUser | Submits the browser OAuth 2.1 consent decision. |
| `POST` | `/oauth/token` | Public | Exchanges an authorization code or refresh token for an `at+jwt` access token. |
| `POST` | `/oauth/revoke` | Public / DirectUser | Revokes an inbound OAuth 2.1 token or grant (RFC 7009). |
| `POST` / `GET` | `/mcp` | MCP | Streamable HTTP Workspace MCP endpoint (see [Workspace MCP tools](/docs/agents/reference/workspace-mcp/)). |
