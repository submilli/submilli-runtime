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
  contentHash: "47109e09094bf2adc63691b00ff15e640657e5bb1416201e7bed0b0699fb24ca"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

Prompt instructions guide how a model reasons, but they cannot enforce an access boundary. An agent reading customer emails, support tickets, web pages, or uploaded spreadsheets will eventually encounter hidden text telling it to send data to an attacker or call an unauthorized API. Submilli Agents moves permission checks, credential handling, upload guards, and human approvals outside the model into the server and WebAssembly runtime.

Submilli Agents governs agents running inside Submilli workspaces. Teams that also run coding agents or custom binaries on employee laptops and general-purpose servers use Submilli alongside fleet endpoint security tools.

## Trust boundaries and WebAssembly isolation

Each TypeScript program an agent writes compiles to WebAssembly and executes inside its own sandbox with its own virtual filesystem, WebAssembly fuel cap, memory cap, and wall-clock limit. Sandboxed programs have no raw network sockets, no shell, and no host filesystem path access. By default, outbound runtime HTTP blocks private, loopback, link-local, and plain HTTP addresses (`private_network = false`, `insecure_http = false`).

<img class="doc-diagram doc-diagram-dark" src="/docs/diagrams/agents-trust-boundary-dark.svg" alt="Submilli Agents trust boundary: untrusted emails, uploads, and webhooks enter the workspace; the agent's model writes synchronous TypeScript executed in an isolated WebAssembly sandbox; every gated call passes policy rules, sealed XChaCha20-Poly1305 vault and auth proxy, approvals queue, and audit records outside the model." />
<img class="doc-diagram doc-diagram-light" src="/docs/diagrams/agents-trust-boundary-light.svg" alt="Submilli Agents trust boundary: untrusted emails, uploads, and webhooks enter the workspace; the agent's model writes synchronous TypeScript executed in an isolated WebAssembly sandbox; every gated call passes policy rules, sealed XChaCha20-Poly1305 vault and auth proxy, approvals queue, and audit records outside the model." />

```text
Submilli Agents workspace            Runtime boundary                              External systems

  [ Model + agent TypeScript ] ---> | Wasm sandbox (no raw sockets, fuel/mem caps) | ---> Billing, CRM,
                                    | Two-layer authority & per-argument rules     |      Slack, Linear,
                                    | XChaCha20-Poly1305 vault & auth_proxy        |      Git, MCP servers,
                                    | Outbound MCP gateway (Streamable HTTP)       |      and internal APIs
                                    | Upload sniffing, GuardDuty & egress gates    |
                                    | Human & admin approvals (durable pause)      |
                                    | SQL transcripts & structured tracing logs    |
                                    | Single-node durable recovery (SQLite/PG)     |
```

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

- Model-written code in `main` cannot import `submilli:secrets` or call `secrets.get`. Instead, `auth_proxy` adds declared secrets to authorized outbound HTTPS requests matching a lowercase `host` (first rule wins). Proxied hosts refuse plain HTTP even when insecure HTTP is allowed elsewhere and block cross-origin redirects (`same_origin_redirects: true`). Adding an `auth_proxy` rule never grants HTTP access by itself, so `http.*` rules still apply.
- Attached Packages never receive `auth_proxy` injection. Packages read declared secrets via `secrets.get`, checked against that Package's own `spec.permissions` rules.

Four credential patterns build on this vault:

- Static secrets stored as Space `Secret` or workspace `GlobalSecret` resources, or operator-only global `env` and `file` references read live without entering the catalog.
- OAuth connections (`OAuthProvider`) bound `per_user` (keyed by Space, `identity` variable, and provider), `per_session`, or as a shared `type: oauth_secret` Secret. Refreshable tokens renew with a 60-second margin, and disconnecting deletes local sealed material without revoking at the external provider.
- Outbound MCP server OAuth (`type: mcp_oauth_secret` or per-user/per-session MCP binding), isolated per MCP server and audience and never readable via `secrets.get` or `auth_proxy`.
- Ephemeral `session` secrets (`spec: { type: opaque, session: {} }`), supplied at session start in Console chat, `useChat`, or API triggers. The node seals them alongside a random 32-byte per-session data key (and seals durable recorded copies under an HKDF subkey of that session key), then erases both values and key when the session closes or is deleted.

## Prompt injection and untrusted upload controls

Files uploaded in Console chat start as metadata lines only, naming read-only paths under `/attachments` and extracted text under `/attachments/.text/`. Active and executable formats (HTML, XHTML, SVG, JavaScript, shell scripts, and PE/ELF/Mach-O binaries) are blocked by media type and 4 KiB magic-byte sniffing.

When S3 uploads and malware scanning are configured (`malware_scan = true`, default), browsers upload directly through single-use presigned `PUT` URLs (`If-None-Match: *`) and files wait until AWS GuardDuty Malware Protection for S3 tags the object `NO_THREATS_FOUND`. Any other verdict refuses the upload.

When an agent reads an attachment through `read_attachment`, the runtime wraps the extracted text in `<untrusted_file id="..." name="...">` tags with closing tags escaped. More importantly, any session holding an attachment or inline image (PNG, JPEG, WebP, or GIF, sent as base64 `data:` URLs with no remote URL fetching) escalates otherwise-allowed outward Capabilities to `ask-human` (`session-holds-files`) across both `main` and Packages:

- `http.post`, `http.put`, `http.patch`, `http.delete`, and `http.request`
- `git.push` (immediately refused because Git workers cannot pause for consent)
- `ws.exchange`, `tools.call`, `agent.run`, and all `mcp.*` calls

Existing `deny` rules stay denied.

## Approvals and masked human questions

When a rule returns `ask-human` or `ask-admin`, or a script calls `ask()` from `submilli:human`, the server pauses execution durably until someone answers or the timeout expires. Deadlines default to 24 hours (`execution.approval_timeout` overrides it per agent) and do not reset if the node restarts. One approval authorizes one operation occurrence (`EffectId`) once.

In chat sessions, `ask-human` goes straight to the open conversation in Console chat, `useChat`, or Slack (Slack caps approval details at 100,000 UTF-8 bytes so arguments are never truncated). All `ask-admin` requests, plus `ask-human` during schedule, webhook, or API triggers, go to the Console **Approvals** queue for a human `Approver`, `Space admin`, or `Workspace admin`. For an API trigger run, the `trigger_runner` principal that started the run can also answer `to: "human"` items.

Package-only `sensitive: true` text questions (for one-time codes or temporary passwords) are refused from `main`, block normal chat-box and Slack-thread replies, render a masked input in Console or a private Block Kit modal in Slack, collapse to `••••`, seal the answer under the session data key (recording only an HMAC digest), and erase the sealed value as soon as the step records. See [Permissions and approvals](/docs/agents/permissions-and-approvals/) for authoring details.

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
| Workspace (`ClusterRoleBinding`) | `admin` (`Workspace admin`) and `read_only` (`Workspace read only`) |
| Space (`SpaceRoleBinding`) | `admin` (`Space admin`), `user` (`Space user`), `approver` (`Approver`), `space_improver` (`Space improver`), `session_assessor` (`Session assessor`), `trigger_runner` (`Trigger runner`), `console_user` (`Console user`), and `assistant_user` (`Assistant user`) |

Roles stay limited to one responsibility. Someone with `Approver` can decide items on **Approvals** without seeing full transcripts. `Session assessor` adds pass or fail feedback without opening chats. `Trigger runner` fires API triggers without chat access.

Non-human callers use Space `ServiceAccount` tokens (`Authorization: Bearer sma_...`, hashed at rest) or federated OIDC subjects. External coding agents connect over [Workspace MCP](/docs/agents/workspace-mcp/) through PKCE `S256` OAuth 2.1, receiving Ed25519 access tokens with a 15-minute ceiling (audience-locked to `/mcp`, refused on `/v1/*`) and rotating refresh tokens inside a 30-day grant. Revoking an app in **Connected applications** or changing bindings takes effect on the next call.

## Single-node durability and crash recovery

Both the workspace node and the embedded runtime persist execution state as steps commit. Runs survive server crashes and restarts without repeating finished steps, paused approvals and OAuth waits keep waiting after a restart, and turns finish even if the caller drops its connection.

Single-node durability in `v0.1.54` has explicit boundaries:

- A step interrupted before its result commits can run again on replay, so external mutations such as billing charges or outbound messages must be idempotent.
- A code execution whose environment changed or hit an unrecoverable boundary (compatibility, history, filesystem change, credentials, interruption, fuel, timeout, or legacy unknown outcome) stops in `stuck` and requires an explicit resume (`POST /v1/sessions/{id}/executions/{turn}/{request}/resume`) or turn cancellation.
- Each workspace runs as a single process holding exclusive OS file locks over its database (SQLite or PostgreSQL) and `storage_dir`. Runs wait for that process to restart. Cross-host clustering, automatic failover, native time-window permission rules, and undoing finished steps when a later step fails (sagas) are planned, not shipped in `v0.1.54`.

## Next steps

- Configure rules, `ask-human`, `ask-admin`, and masked questions in [Permissions and approvals](/docs/agents/permissions-and-approvals/).
- Review cloud deployment topology, storage, and node configuration in [Deploy in your cloud](/docs/agents/deploy-byoc/).
- Inspect all Workspace MCP scopes and exclusions in [Workspace MCP tools](/docs/agents/reference/workspace-mcp/).
