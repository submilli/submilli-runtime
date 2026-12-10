---
title: "Security architecture"
description: "How Submilli Agents isolates agent-written code in WebAssembly, enforces permissions outside the model, seals credentials, guards untrusted uploads, and recovers from crashes."
slug: agents/security
docType: explanation
product: agents
sidebar:
  label: "Security architecture"
  order: 10
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "c3ce448dcebb8f8422aeec22670e04ef0080cedfeb2726d7fffb92ae85e6ecaf"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

Prompt instructions guide how a model reasons, but they cannot enforce an access boundary. An agent reading customer emails, support tickets, web pages, or uploaded spreadsheets will eventually encounter hidden text telling it to send data to an attacker or call an unauthorized API. Submilli Agents moves permission checks, credential handling, upload guards, and human approvals outside the model into the server and WebAssembly runtime.

Submilli Agents governs agents running inside Submilli workspaces. Teams that also run coding agents or custom binaries on employee laptops and general-purpose servers use Submilli alongside fleet endpoint security tools.

## Trust boundaries and WebAssembly isolation

Each TypeScript program an agent writes compiles to WebAssembly and executes inside its own sandbox with its own virtual filesystem, WebAssembly fuel cap, memory cap, and wall-clock limit. Sandboxed programs have no raw network sockets, no shell, and no host filesystem path access. By default, outbound runtime HTTP blocks private, loopback, link-local, and plain HTTP addresses (`private_network = false`, `insecure_http = false`).

<img class="doc-diagram doc-diagram-dark" src="/docs/diagrams/agents-trust-boundary-dark.svg" alt="Submilli Agents trust boundary diagram showing untrusted emails, uploads, and webhooks entering the workspace, the agent's model writing synchronous TypeScript in an isolated WebAssembly sandbox, and gated calls passing policy rules, the XChaCha20-Poly1305 vault and auth proxy, the approvals queue, and audit records outside the model." />
<img class="doc-diagram doc-diagram-light" src="/docs/diagrams/agents-trust-boundary-light.svg" alt="Submilli Agents trust boundary diagram showing untrusted emails, uploads, and webhooks entering the workspace, the agent's model writing synchronous TypeScript in an isolated WebAssembly sandbox, and gated calls passing policy rules, the XChaCha20-Poly1305 vault and auth proxy, the approvals queue, and audit records outside the model." />

The runtime checks each permission-gated operation against your rules and pauses calls that need human consent. Those checks enforce what an agent is allowed to do. They do not decide whether an allowed operation is the wise business response to untrusted input.

## Two-layer authority and session pinning

Authority inside a workspace sits on two layers:

1. Workspace admins manage global resources (models, Packages, outbound MCP servers, webhooks, OAuth providers, skill repositories, global secrets, and global volumes) and grant chosen items to each `Space` in `Space.spec.grants`.
2. Space admins define `Agent` documents inside those Space grants, placing ordered rules under `spec.permissions` for `main` and each selected Package. A Space admin cannot widen Space grants, and admission refuses rules targeting unselected Packages.

Opening a session pins the agent revision, Space revision, Package commits, mounts, variables, and secret references. Editing an agent afterward does not quietly rewrite rules for a session already in flight. Live revocations still take immediate effect because runtime checks intersect pinned definitions with current state. Dropping a Space grant, deleting a secret, disconnecting OAuth, or tightening a rule to `deny` or `ask-admin` applies on the next call.

Session variables participate directly in policy filters (`${vars.NAME}`), so treat their source as part of your trust boundary. Console channels bind `identity` and `email` from verified OIDC sign-in claims and reject caller overrides. Embedded `useChat` and API trigger callers are trusted backends that supply variables such as `customerId` from their own authenticated server state.

## Credential isolation and the XChaCha20-Poly1305 vault

Stored `Secret` and `GlobalSecret` values, OAuth tokens, PKCE verifiers, and dynamic client registrations are encrypted with `XChaCha20-Poly1305` (`SingleKeyVault`) using a 32-byte node secret and domain-specific associated data so ciphertexts cannot be transplanted across secrets or sessions. Resource API and Workspace MCP reads redact stored values to `value_set: true`.

Code accesses credentials through one of two mutually exclusive paths:

- Model-written code in `main` cannot import `submilli:secrets` or call `secrets.get`. Instead, `auth_proxy` adds declared secrets to authorized outbound HTTPS requests matching a lowercase `host` (first rule wins). Proxied hosts refuse plain HTTP even when insecure HTTP is allowed elsewhere and automatically block cross-origin redirects so credentials cannot leak to another host. Adding an `auth_proxy` rule never grants HTTP access by itself, so `http.*` rules still apply.
- Attached Packages never receive `auth_proxy` injection. Packages read declared secrets via `secrets.get`, checked against that Package's own `spec.permissions` rules.

Four credential patterns build on this vault:

- Static secrets stored as Space `Secret` or workspace `GlobalSecret` resources, or operator-only global `env` and `file` references read live without entering the catalog.
- OAuth connections (`OAuthProvider`) bound `per_user` (keyed by Space, `identity` variable, and provider), `per_session`, or as a shared `type: oauth_secret` Secret. Refreshable tokens renew with a 60-second margin, and disconnecting deletes local sealed material without revoking at the external provider.
- Outbound MCP server OAuth (`type: mcp_oauth_secret` or per-user/per-session MCP binding), isolated per MCP server and audience and never readable via `secrets.get` or `auth_proxy`.
- Ephemeral `session` secrets (`spec: { type: opaque, session: {} }`), supplied at session start in Console chat, `useChat`, or API triggers. The node seals them alongside a random 32-byte per-session data key (and seals durable recorded copies under an HKDF subkey of that session key), then erases both values and key when the session closes or is deleted.

## Prompt injection and untrusted upload controls

Files uploaded in Console chat start as metadata lines only, naming read-only paths under `/attachments` and extracted text under `/attachments/.text/`. Active and executable formats (HTML, XHTML, SVG, JavaScript, shell scripts, and PE/ELF/Mach-O binaries) are blocked by media type and 4 KiB magic-byte sniffing.

When S3 uploads and malware scanning are configured (`malware_scan = true`, default), browsers upload directly through single-use presigned `PUT` URLs (`If-None-Match: *`) and files wait until AWS GuardDuty Malware Protection for S3 tags the object `NO_THREATS_FOUND`. Any other verdict refuses the upload.

When an agent reads an attachment through `read_attachment`, the runtime wraps the extracted text in `<untrusted_file id="..." name="...">` tags and escapes closing tags. Any session holding an attachment or inline image (PNG, JPEG, WebP, or GIF sent as base64 `data:` URLs, with no remote URL fetching) also upgrades allowed outbound Capabilities to `ask-human` (`session-holds-files`) for both `main` and Packages:

- `http.post`, `http.put`, `http.patch`, `http.delete`, and `http.request`
- `git.push` (refused immediately because Git workers cannot pause for approval)
- `ws.exchange`, `tools.call`, `agent.run`, and all `mcp.*` calls

Any `deny` rule still blocks the call.

## Approvals and masked human questions

Whenever a policy rule returns `ask-human` or `ask-admin`, or a program calls `ask()` from `submilli:human`, the server saves the run state and waits for an answer. By default, a wait expires after 24 hours (you can set a different limit per agent in `execution.approval_timeout`), and server restarts keep that original expiry clock. Approving a prompt authorizes that single call. If the script tries the same action again later, the runtime asks again.

Chat sessions deliver `ask-human` directly inside Console chat, `useChat`, or Slack. Slack refuses requests whose approval details pass 100,000 UTF-8 bytes so reviewers never sign off on truncated arguments. All `ask-admin` prompts, along with `ask-human` prompts from schedules, webhooks, and API triggers, route to the Console **Approvals** queue for a human **Approver**, **Space admin**, or **Workspace admin**. On API triggers, the `trigger_runner` principal that started the run can also answer `to: "human"` prompts.

Packages can ask for one-time codes or temporary passwords with `sensitive: true` (`main` cannot). Normal chat boxes and Slack threads ignore replies to those prompts. Console shows a masked field and Slack opens a private Block Kit modal, both collapsing to `••••` on submit. The server seals the value under the session data key, keeps only an HMAC digest in logs, and wipes the sealed value once the step records. See [Permissions and approvals](/docs/agents/permissions-and-approvals/) for authoring details.

## Audit evidence and session transcripts

Execution and governance records live in two places in `v0.1.54`:

- Operational SQL tables hold immutable YAML revisions, session transcripts (pinned revisions, executed TypeScript, Capability decisions, fuel, tokens, and cost), approval records, trigger ticks, and webhook deliveries. Read them in the Console (**Activity**, **Steps**, **Track record**, **Side by side**), over REST (`/v1/sessions/{id}/transcript`), or via Workspace MCP (`read_transcript`, `list_code_executions`).
- Standard stdout/stderr `tracing` logs emit structured records for committed approval transitions and Workspace MCP tool calls (principal, grant ID or token hash, tool name, and success flag, with no arguments, tokens, transcript prose, or volume bytes).

Standalone [Submilli Runtime (`submilli-server`)](/docs/runtime/reference/audit-trail/) supports `logging.audit.file` (`submilli.audit/1`) logfmt files. `submilli-agents-server` does not ship that logfmt sink or a workspace-wide admin audit-log view in `v0.1.54`.

## Sign-in, RBAC, and inbound OAuth 2.1

Users sign in via configured OIDC identity providers matched by verified subject or verified email against a pre-registered `User` resource. Unknown accounts get HTTP `403` (`not_a_user`). Browser sessions use host-only, `HttpOnly`, `SameSite=Lax` cookies (`submilli_id` and `submilli_refresh`) scoped to the workspace prefix so one browser can sign in to separate workspaces independently.

Permissions use fixed roles assigned through `ClusterRoleBinding` and `SpaceRoleBinding`:

| Binding | Roles |
| --- | --- |
| Workspace (`ClusterRoleBinding`) | `admin` (Workspace admin) and `read_only` (Workspace read only) |
| Space (`SpaceRoleBinding`) | `admin` (Space admin), `user` (Space user), `approver` (Approver), `space_improver` (Space improver), `session_assessor` (Session assessor), `trigger_runner` (Trigger runner), `console_user` (Console user), and `assistant_user` (Assistant user) |

Each role covers a narrow job. For example, an **Approver** can decide items in **Approvals** and still cannot read full session transcripts, a **Session assessor** can record pass or fail ratings while locked out of chats, and a **Trigger runner** can start API triggers only.

Non-human callers authenticate with Space `ServiceAccount` tokens (`Authorization: Bearer sma_...`, stored hashed) or federated OIDC subjects. External coding agents connect to [Workspace MCP](/docs/agents/workspace-mcp/) using PKCE `S256` OAuth 2.1. Issued Ed25519 access tokens last at most 15 minutes, are locked to `/mcp` (rejected on `/v1/*`), and pair with rotating refresh tokens inside a 30-day grant. Revoking an app under **Connected applications** or editing role bindings applies on the next request.

## Single-node durability and crash recovery

As each step finishes, the workspace node and embedded runtime save execution state to disk. If the process crashes or restarts, finished steps are not repeated, paused approvals and OAuth waits stay open, and an in-flight turn keeps running even when the caller disconnects.

Keep these `v0.1.54` limits in mind:

- A step interrupted before its result commits can run again on replay, so external mutations such as billing charges or outbound messages must be idempotent.
- A code execution whose environment changed or hit an unrecoverable boundary (compatibility, history, filesystem change, credentials, interruption, fuel, timeout, or legacy unknown outcome) stops in `stuck` and requires an explicit resume (`POST /v1/sessions/{id}/executions/{turn}/{request}/resume`) or turn cancellation.
- Each workspace runs as a single process holding exclusive OS file locks over its database (SQLite or PostgreSQL) and `storage_dir`. Runs wait for that process to restart. Multi-node clustering, cross-host takeover, native time-window permission rules, and undoing finished steps when a later step fails (sagas) are planned for later releases.

To put these controls to work, author default-deny rules and approval cards in [Permissions and approvals](/docs/agents/permissions-and-approvals/), check cloud storage and container settings in [Deploy in your cloud](/docs/agents/deploy-byoc/), or inspect Workspace MCP scope limits in [Workspace MCP tools](/docs/agents/reference/workspace-mcp/).
