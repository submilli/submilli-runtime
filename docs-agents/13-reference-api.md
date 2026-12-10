---
title: "HTTP API reference"
description: "Complete v0.1.54 reference for Submilli Agents HTTP endpoints, authentication credentials, API triggers, useChat streaming, approvals, proposals, and OAuth 2.1 routes."
slug: agents/reference/api
docType: reference
product: agents
sidebar:
  label: "HTTP API"
  order: 13
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "4cb1dac122000b11b13f68a44caf5a72c98d28d5a65cebc8170b86f6e842916b"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

On hosted cloud, all paths on this page live under your workspace base URL `https://agents.submilli.ai/w/<workspace>` (for example `https://agents.submilli.ai/w/pied-piper/v1/documents`). On single-tenant deployments, paths live directly under `public_url`.

## Authentication and error envelope

Endpoints accept one of five credential classes:

| Auth class | Accepted credentials |
| --- | --- |
| `Principal` | `Authorization: Bearer <OIDC ID token>`, `Authorization: Bearer sma_<service-account-token>`, inbound OAuth 2.1 REST token (`Authorization: Bearer <at+jwt>` with `aud = {issuer}/v1` and `scope = api`, rejected on DirectUser console routes (`/v1/console/agents`, `/v1/console/sessions`, `/v1/console/sessions/{id}/chat`), `/v1/connections*`, `/oauth/*`, and `/mcp`), or browser session cookies (`submilli_id` and `submilli_refresh`, enforcing `Origin` on non-safe methods). Rejects `sct_` chat tokens with `401`. |
| `ChatToken` | `Authorization: Bearer sct_<jwt>` returned by `POST /v1/sessions` or `POST /v1/sessions/{id}/chat-token`. |
| `DirectUser` | Browser session cookies or external OIDC ID token for a workspace `User` (rejects service accounts and `at+jwt`). |
| `MCP` | `Authorization: Bearer sma_<token>` or MCP OAuth `at+jwt` (`aud = {issuer}/mcp`). |
| `Signed URL / Webhook` | Query-signed object link or provider webhook signature. |

Errors return JSON `{"code": string, "message": string, "path"?: string}` mapped to `400` (invalid), `401` (unauthenticated), `403` (forbidden), `404` (not found), `409` (conflict), or `503` (unavailable).

## Health and readiness

| Method | Path | Auth | Behavior |
| --- | --- | --- | --- |
| `GET` | `/healthz` | None | Process liveness (`200 ok\n`) |
| `GET` | `/readyz` | None | Checks database connectivity with 2-second timeout (`200 ok\n` or `503 not ready\n`) |

## Documents and resource catalog

| Method | Path | Auth | Request / Response |
| --- | --- | --- | --- |
| `POST` | `/v1/documents` | Principal | Query `?dry_run=true` (default `false`). Body (8 MiB max): multi-document YAML stream or JSON `{"documents": Document[], "atomic"?: bool, "skill_repositories"?: Record<string, string>}`. Returns `DocumentOutcome[]` when applying, or `{ outcomes, agents, permission_findings? }` when `dry_run=true`. |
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
| `POST` | `/v1/spaces/{space}/triggers/{name}/run` | Principal | Fires a schedule trigger immediately (`201 {"session": "..."}`). |
| `POST` | `/v1/spaces/{space}/triggers/{name}/runs` | Principal (`trigger_runner`) | Starts an API trigger run. Requires header `Idempotency-Key: <key>`. Body: `{"variables": Record<string, string>, "secrets"?: Record<string, string>}`. Returns `201` (new) or `200` (idempotent match) `{"session": "..."}`. `409` on `idempotency_key_reused`, `not_an_api_trigger`, or `run_overlapped`. |
| `GET` | `/v1/spaces/{space}/triggers/{name}/runs/{session}` | Principal | Polls API run status: `{ state: "running" }`, `{ state: "succeeded", result }`, `{ state: "inconclusive", answer }`, `{ state: "failed", reason }`, or `{ state: "cancelled" }`, plus `questions: Approval[]`. |
| `GET` | `/v1/spaces/{space}/triggers/{name}/ticks` | Principal | Lists recorded schedule ticks (latest first). |
| `GET` | `/v1/spaces/{space}/trigger-starts` | Principal | Query `?triggers=["t1","t2"]`. Latest start status per trigger (`webhooks_visible`, `items`). |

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
| `GET` | `/v1/sessions/{id}/browser` | Principal | Live browser status (`none` or `live` with `may_control`). |
| `GET` | `/v1/sessions/{id}/browser/live-view` | Principal | Live cloud browser view URLs (`?refresh=true`). |
| `GET` / `POST` | `/v1/sessions/{id}/interactions` | Principal | Lists or responds to session interactions (`POST .../interactions/{interaction}`). |

## Approvals and human questions

| Method | Path | Auth | Request / Response |
| --- | --- | --- | --- |
| `GET` | `/v1/approvals` | Principal | Lists approvals in `?space=...` (optional `status`, `decided_since`, `cursor`, `limit`). Pending items come first (oldest first), followed by completed items (newest decision first). |
| `GET` | `/v1/approvals/count` | Principal | Returns `{"count": N}` waiting on caller in `?space=...`. |
| `GET` | `/v1/approvals/{id}` | Principal | Reads one approval or question record (`can_decide`, `can_decide_in_chat`). |
| `POST` | `/v1/approvals/{id}/decision` | Principal | Decides an admin-queue approval or trigger question (`{"decision": "approve"}`, `{"decision": "deny", "reason"?: "..."}`, or `{"decision": "answer", "answer": ...}`). Human approvers only for admin queue. Initiating `trigger_runner` may also answer `to: "human"` API-trigger items. |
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
| `POST` | `/v1/spaces/{space}/learner-setup` | Principal (**Space admin**) | Prepares default learner resources for an agent. |
| `POST` | `/v1/sessions/{id}/revert-learner-run` | Principal (**Space admin**) | Reverts the latest eligible closed learner run. |
| `GET` | `/v1/spaces/{space}/memories/{memory}/notes` | Principal | Lists notes and overview for a `Memory` (or `.../notes/{id}` for one note). |
| `POST` | `/v1/spaces/{space}/memories/{memory}/commit` | Principal | Commits staged Memory note edits or retirements to the Memory Git repo. |

## Uploads, Volumes, Packages, Skills, Slack, and webhooks

| Method | Path | Auth | Behavior |
| --- | --- | --- | --- |
| `POST` / `GET` | `/v1/sessions/{id}/uploads` | Principal | Requests presigned upload (`{ name, mediaType, size }` -> `201 { upload, link }`) or lists unsent uploads. |
| `POST` | `/v1/sessions/{id}/uploads/{upload}/complete` | Principal | Marks an uploaded object complete. |
| `DELETE` | `/v1/sessions/{id}/uploads/{upload}` | Principal | Cancels an unsent upload. |
| `GET` | `/v1/sessions/{id}/uploads/{upload}/download` | Principal | Redirects (`302`) to a 5-minute signed download URL. |
| `PUT` / `GET` | `/v1/objects/{*key}` | Signed URL | Local-disk development object upload/download handler. |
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
| `POST` | `/v1/webhooks/{endpoint}` | Webhook signature | Inbound Linear or Google Cloud Pub/Sub receiver (1 MiB max body). |
| `GET` | `/v1/webhooks/{name}/history` | Principal | Recent delivery history for a `Webhook`. |
| `POST` | `/v1/spaces/{space}/slack-directory` | Principal | Looks up Slack channels and users for a Space Slack token. |
| `GET` | `/v1/spaces/{space}/channels/{channel}/slack-status` | Principal | Checks Socket Mode connection status for a Slack channel. |

## Auth, service-account tokens, OAuth connections, and MCP

| Method | Path | Auth | Behavior |
| --- | --- | --- | --- |
| `GET` | `/v1/auth/configuration` | None | Public OIDC sign-in configuration and client settings for the workspace. |
| `GET` | `/v1/auth/login` | None | Starts browser OIDC sign-in redirect. |
| `GET` | `/v1/auth/callback` | None | Completes browser OIDC sign-in, sets workspace session cookies, and redirects back. |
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
| `GET` | `/v1/oauth/callback` | OAuth state | Browser callback for outbound OAuth connections. |
| `GET` / `DELETE` | `/v1/connections[/{id}]` | DirectUser | Lists or revokes inbound **Connected applications** (OAuth 2.1 grants for REST API or MCP). |
| `GET` | `/.well-known/oauth-authorization-server` | Public | Inbound OAuth 2.1 authorization server metadata (RFC 8414). |
| `GET` | `/.well-known/oauth-protected-resource/{v1\|mcp}` | Public | Inbound protected resource metadata for REST API or MCP (RFC 9728). |
| `GET` | `/oauth/jwks` | Public | Ed25519 JSON Web Key Set for verifying inbound `at+jwt` tokens. |
| `POST` | `/oauth/register` | Public | Dynamic Client Registration for inbound OAuth 2.1 clients (RFC 7591). |
| `GET` | `/oauth/authorize` | DirectUser | Starts the browser OAuth 2.1 PKCE consent flow. |
| `POST` | `/oauth/approve` | DirectUser | Submits the browser OAuth 2.1 consent decision. |
| `POST` | `/oauth/token` | Public | Exchanges an authorization code or refresh token for an `at+jwt` access token. |
| `POST` | `/oauth/revoke` | Public / DirectUser | Revokes an inbound OAuth 2.1 token or grant (RFC 7009). |
| `POST` / `GET` | `/mcp` | MCP | Streamable HTTP Workspace MCP endpoint (see [Workspace MCP tools](/docs/agents/reference/workspace-mcp/)). |
