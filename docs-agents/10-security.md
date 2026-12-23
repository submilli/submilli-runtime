---
title: "Security architecture"
description: "How Submilli Agents isolates agent-written code in WebAssembly, enforces permissions outside the model, seals credentials, guards untrusted uploads, and recovers from crashes."
slug: agents/security
docType: explanation
product: agents
sidebar:
  label: "Security architecture"
  order: 10
---

Prompt instructions guide how a model reasons, but they cannot enforce an access boundary. An agent reading customer emails, support tickets, web pages, or uploaded spreadsheets will eventually encounter hidden text telling it to send data to an attacker or call an unauthorized API. Submilli Agents moves permission checks, credential handling, upload guards, and human approvals outside the model into the server and WebAssembly runtime.

Submilli Agents governs agents running inside Submilli workspaces. Teams that also run coding agents or custom binaries on employee laptops and general-purpose servers use Submilli alongside fleet endpoint security tools.

## Controls at a glance

| Control | What it does |
| --- | --- |
| [Permissions](#two-layer-authority-and-session-pinning) | Checks each gated call and its arguments against your rules, outside the model |
| [Isolation](#trust-boundaries-and-webassembly-isolation) | Runs each program in its own WebAssembly sandbox with no raw network sockets or host file access |
| [Credentials](#credential-isolation-and-the-xchacha20-poly1305-vault) | Seals stored secrets. Code the model writes cannot read them |
| [Uploads](#prompt-injection-and-untrusted-upload-controls) | Asks a person before outbound writes and MCP calls once a session holds a file or an image |
| [Approvals](#approvals-and-masked-human-questions) | Pauses a call until a person decides. By default, a wait expires after 24 hours |
| [Access](#sign-in-rbac-and-inbound-oauth-21) | Signs people in through your identity provider and gives each role a narrow job |
| [Audit](#audit-evidence-and-session-transcripts) | Stores transcripts, usage and approval decisions |
| [Durability](#single-node-durability-and-crash-recovery) | Does not repeat finished steps after a server restart. On by default |

## Trust boundaries and WebAssembly isolation

Each TypeScript program an agent writes compiles to WebAssembly and executes inside its own sandbox with its own virtual filesystem, WebAssembly fuel cap, memory cap, and wall-clock limit. Sandboxed programs have no raw network sockets, no shell, and no host filesystem path access. By default, outbound runtime HTTP blocks private, loopback, link-local, and plain HTTP addresses (`private_network = false`, `insecure_http = false`).

<figure class="doc-diagram-figure">
  <button type="button" class="doc-diagram-trigger" aria-label="Expand diagram of Submilli Agents trust boundary">
    <img class="doc-diagram doc-diagram-dark" src="/docs/diagrams/agents-trust-boundary-dark.svg" alt="Submilli Agents trust boundary diagram separating untrusted inputs (emails, uploads with optional S3 GuardDuty scanning, webhooks, chat), the configured model endpoint (Anthropic, OpenAI, Amazon Bedrock, Google Gemini, xAI, or an OpenAI-compatible endpoint receiving messages, inline images, and eligible PDF content), the WebAssembly sandbox inside the workspace (agent-written TypeScript with no raw sockets, host filesystem, or main secrets.get), and server-side permission rules, XChaCha20-Poly1305 vault, optional auth proxy for main HTTPS, approvals queue, and session transcripts outside the sandbox." />
    <img class="doc-diagram doc-diagram-light" src="/docs/diagrams/agents-trust-boundary-light.svg" alt="Submilli Agents trust boundary diagram separating untrusted inputs (emails, uploads with optional S3 GuardDuty scanning, webhooks, chat), the configured model endpoint (Anthropic, OpenAI, Amazon Bedrock, Google Gemini, xAI, or an OpenAI-compatible endpoint receiving messages, inline images, and eligible PDF content), the WebAssembly sandbox inside the workspace (agent-written TypeScript with no raw sockets, host filesystem, or main secrets.get), and server-side permission rules, XChaCha20-Poly1305 vault, optional auth proxy for main HTTPS, approvals queue, and session transcripts outside the sandbox." />
    <span class="doc-diagram-hint" aria-hidden="true">Expand diagram</span>
  </button>
  <details class="doc-diagram-summary">
    <summary>Diagram summary</summary>
    <ul>
      <li><strong>Untrusted inputs:</strong> Emails, tickets, webhooks, chat messages, and uploaded files (optionally scanned by AWS GuardDuty when S3 uploads are enabled) enter the workspace. Sessions holding uploads or inline images automatically escalate allowed outbound writes and MCP calls to <code>ask-human</code>.</li>
      <li><strong>Configured model endpoint (outside the sandbox):</strong> Your chosen <code>ModelProvider</code> (Anthropic, OpenAI, Amazon Bedrock, Google Gemini, xAI, or an OpenAI-compatible endpoint) receives conversation messages, tool results, inline images, and eligible PDF content, and proposes TypeScript code. It does not execute inside WebAssembly.</li>
      <li><strong>WebAssembly sandbox (inside the workspace):</strong> Agent-written synchronous TypeScript compiles and runs inside an isolated WebAssembly sandbox with no raw sockets, no host filesystem access, and no <code>main</code> access to <code>secrets.get</code>.</li>
      <li><strong>Permissions, vault, and durability (outside the model and sandbox):</strong> Every gated operation passes per-caller permission checks (<code>allow</code>, <code>deny</code>, <code>ask-human</code>, <code>ask-admin</code>). Sealed credentials stay in the <code>XChaCha20-Poly1305</code> vault and are injected into matching <code>main</code> HTTPS calls via <code>auth_proxy</code> (or read by explicitly authorized Packages via <code>secrets.get</code>), backed by single-node durable checkpoints.</li>
      <li><strong>Outputs and records:</strong> Only allowed calls reach external APIs and MCP servers. Calls that need approval pause until a decision or timeout. SQL stores transcripts, approval decisions, and session fuel and cost totals.</li>
    </ul>
  </details>
</figure>

Stored data and model traffic follow separate network boundaries. In a [bring-your-own-cloud deployment](/docs/agents/deploy-byoc/), catalog documents, SQL transcripts, volumes, sealed vault records, and optional S3 upload buckets stay inside your VPC, database, and storage accounts. For hosted workspaces, Submilli manages that storage. In both deployments, outbound inference requests (conversation messages, tool outputs, inline images, and newer `read_attachment` PDFs that fit provider limits, with older PDFs sent as extracted text) go to your configured `ModelProvider` endpoint, where the model provider runs inference in its own environment. Pointing Amazon Bedrock at an AWS PrivateLink VPC endpoint keeps that inference traffic off the public internet without changing that Bedrock operates its own model deployment accounts.

The runtime checks each permission-gated operation against your rules and pauses calls that need human consent. Those checks enforce what an agent is allowed to do. They do not decide whether an allowed operation is the wise business response to untrusted input.

## Two-layer authority and session pinning

Authority inside a workspace sits on two layers:

1. Workspace admins manage global resources (models, Packages, outbound MCP servers, webhooks, OAuth providers, skill repositories, global secrets, and global volumes) and grant chosen items to each `Space` in `Space.spec.grants`.
2. Space admins define `Agent` documents inside those Space grants, placing ordered rules under `spec.permissions` for `main` and each selected Package. A Space admin cannot widen Space grants, and admission refuses rules targeting unselected Packages. These rules use the same language as the permissions in a [Submilli Runtime Blueprint](/docs/runtime/reference/permissions/).

Opening a session pins its agent revision, Space revision, Package commits, mounts, variables, and secret references. Editing an agent later never widens access for a session already running. Tighter live rules take effect at two runtime checkpoints:

1. **Before a program starts or replays:** When the runtime builds an execution store, it reads the current permission rules and intersects them with the session's pinned rules. New denials, revoked grants, or upgraded `ask-admin` rules override earlier allows.
2. **When a paused approval is approved:** Before resuming, the runtime checks current permission rules again and denies the call if a rule now blocks it or raised an `ask-human` check to `ask-admin`.

Calls inside a program that is already running do not re-read the catalog on every step. Policy tightenings apply at the next store setup, replay, or approval resolution (and on the next API or MCP call for principal and grant checks).

Session variables participate directly in permission filters (`${vars.NAME}`), so treat their source as part of your trust boundary. On Console channels, only a variable literally named `email` is populated automatically by name from verified OIDC claims. Any other verified identity variable must declare `identity: true` in `spec.variables` (no `default` allowed), which Console binds to the verified `<provider>:<subject>` string and protects against caller overrides. Ordinary required variables (including one named `identity` without `identity: true`) remain caller-supplied. Embedded `useChat` and API trigger callers are trusted backends that supply variables such as `customerId` from their own authenticated server state.

## Credential isolation and the XChaCha20-Poly1305 vault

Stored `Secret` and `GlobalSecret` values, outbound OAuth tokens, PKCE verifiers, and encrypted outbound OAuth client credentials are sealed with `XChaCha20-Poly1305` using a 32-byte node secret and domain-specific associated data so ciphertexts cannot be transplanted across secrets or sessions. Resource API and Workspace MCP reads redact stored secret values to `value_set: true`. Inbound Workspace MCP OAuth uses public clients (`token_endpoint_auth_method: "none"`, with no client secret), so their non-secret registration metadata (`id`, `name`, `redirect_uris`) is stored directly in SQL (`mcp_clients`).

Code accesses credentials through one of two mutually exclusive paths:

- Model-written code in `main` cannot import `submilli:secrets` or call `secrets.get`. Instead, `auth_proxy` adds declared secrets to authorized outbound HTTPS requests matching a lowercase `host` (first rule wins). Proxied hosts refuse plain HTTP even when insecure HTTP is allowed elsewhere and automatically block cross-origin redirects so credentials cannot leak to another host. Adding an `auth_proxy` rule never grants HTTP access by itself, so `http.*` rules still apply.
- Attached Packages never receive `auth_proxy` injection. Packages read declared secrets via `secrets.get`, checked against that Package's own `spec.permissions` rules.

Four credential patterns build on this vault:

- Static secrets stored as Space `Secret` or workspace `GlobalSecret` resources, or operator-only global `env` and `file` references read live without entering the catalog.
- OAuth connections (`OAuthProvider`) bound `per_user` (keyed by Space, `identity` variable, and provider), `per_session`, or as a shared `type: oauth_secret` Secret. Refreshable tokens renew with a 60-second margin, and disconnecting deletes local sealed material without revoking at the external provider.
- Outbound MCP server OAuth (`type: mcp_oauth_secret` or per-user/per-session MCP binding), isolated per MCP server and audience and never readable via `secrets.get` or `auth_proxy`.
- Ephemeral `session` secrets (`spec: { type: opaque, session: {} }`), supplied at session start in Console chat, `useChat`, or API triggers. The server seals them alongside a random 32-byte per-session data key (and seals durable recorded copies under an HKDF subkey of that session key), then erases both values and key when the session closes or is deleted.

## Prompt injection and untrusted upload controls

Files uploaded in Console chat start as metadata lines only, naming read-only paths under `/attachments` and extracted text under `/attachments/.text/`. Active and executable formats (HTML, XHTML, SVG, JavaScript, shell scripts, and PE/ELF/Mach-O binaries) are blocked by media type and 4 KiB magic-byte sniffing.

When S3 uploads and malware scanning are configured (`malware_scan = true`, default), browsers upload directly through single-use presigned `PUT` URLs (`If-None-Match: *`) and files wait until AWS GuardDuty Malware Protection for S3 tags the object `NO_THREATS_FOUND`. Any other verdict refuses the upload.

When an agent reads an attachment through `read_attachment`, the runtime wraps the extracted text in `<untrusted_file id="..." name="...">` tags and escapes closing tags. For providers that support whole-PDF inputs, eligible recent PDFs are also sent to the configured model provider as document blocks within request limits. Any session holding an attachment or inline image (PNG, JPEG, WebP, or GIF sent as base64 `data:` URLs, with no remote URL fetching) also upgrades allowed outbound Capabilities to `ask-human` (`session-holds-files`) for both `main` and Packages:

- `http.post`, `http.put`, `http.patch`, `http.delete`, and `http.request`
- `git.push` (refused immediately because Git workers cannot pause for approval)
- `ws.exchange`, `tools.call`, `agent.run`, and all `mcp.*` calls

Any `deny` rule still blocks the call.

## Approvals and masked human questions

Whenever a permission rule returns `ask-human` or `ask-admin`, or a program calls `ask()` from `submilli:human`, the server saves the run state and waits for an answer. By default, a wait expires after 24 hours (you can set a different limit per agent in `execution.approval_timeout`), and server restarts keep that original expiry clock. Approving a prompt authorizes that single call. If the script tries the same action again later, the runtime asks again.

Chat sessions deliver `ask-human` directly inside Console chat, `useChat`, or Slack. Slack refuses requests whose approval details pass 100,000 UTF-8 bytes so reviewers never sign off on truncated arguments. All `ask-admin` prompts, along with `ask-human` prompts from schedules, webhooks, and API triggers, route to the Console **Approvals** queue for a human **Approver**, **Space admin**, or **Workspace admin**. On API triggers, the `trigger_runner` principal that started the run can also answer `to: "human"` prompts.

Packages can ask for one-time codes or temporary passwords with `sensitive: true` (`main` cannot). Normal chat boxes and Slack threads ignore replies to those prompts. Console shows a masked field and Slack opens a private Block Kit modal, both collapsing to `••••` on submit. The vault seals the answer for that approval. Transcripts, call logs, and API responses omit the plaintext. Once the step records or the session closes, the server erases the sealed answer. Only a keyed digest remains in SQL. See [Permissions and approvals](/docs/agents/permissions-and-approvals/) for authoring details.

## Audit evidence and session transcripts

Execution and governance records live in two places:

- SQL stores resource revisions, transcripts, usage, approval decisions, trigger ticks, and webhook deliveries. Inspect runs under **Activity** in the Console or use the [HTTP API](/docs/agents/reference/api/). Transcripts and session summaries do not record a separate event for each allowed call or each denial the program catches.
- Standard stdout/stderr `tracing` logs emit structured records for committed approval transitions and Workspace MCP tool calls (principal, grant ID or token hash, tool name, and success flag, with no arguments, tokens, transcript prose, or volume bytes).

Standalone [Submilli Runtime (`submilli-server`)](/docs/runtime/reference/audit-trail/) supports `logging.audit.file` (`submilli.audit/1`) logfmt files. `submilli-agents-server` does not ship that logfmt sink or a workspace-wide admin audit-log view.

## Sign-in, RBAC, and inbound OAuth 2.1

Users sign in via configured OIDC identity providers matched by verified subject or verified email against a pre-registered `User` resource. Unknown accounts get HTTP `403` (`not_a_user`). Browser sessions use host-only, `HttpOnly`, `SameSite=Lax` cookies (`submilli_id` and `submilli_refresh`) scoped to the workspace prefix so one browser can sign in to separate workspaces independently.

The [roles reference](/docs/agents/reference/resources/#roles) lists the permissions assigned through `ClusterRoleBinding` and `SpaceRoleBinding`.

Each role covers a narrow job. For example, an **Approver** can decide items in **Approvals** and still cannot read full session transcripts, a **Session assessor** can record pass or fail ratings while locked out of chats, and a **Trigger runner** can start API triggers only.

Non-human callers authenticate with Space `ServiceAccount` tokens (`Authorization: Bearer sma_...`, stored hashed) or federated OIDC subjects. External coding agents connect to [Workspace MCP](/docs/agents/workspace-mcp/) using PKCE `S256` OAuth 2.1. Issued Ed25519 access tokens last at most 15 minutes, are locked to `/mcp` (rejected on `/v1/*`), and pair with rotating refresh tokens inside a 30-day grant. Revoking an app under **Connected applications** or editing role bindings applies on the next request.

## Single-node durability and crash recovery

Durable execution is on by default in Submilli Agents. Standalone Submilli Runtime keeps it [off by default](/docs/runtime/reference/run-recovery/). As each step finishes, the workspace server and embedded runtime save execution state to disk. If the process crashes or restarts, finished steps are not repeated, paused approvals and OAuth waits stay open, and an in-flight turn keeps running even when the caller disconnects.

Keep these limits in mind:

- A step interrupted before its result commits can run again on replay, so external mutations such as billing charges or outbound messages must be idempotent.
- A code execution whose environment changed or hit an unrecoverable boundary (compatibility, history, filesystem change, credentials, interruption, fuel, timeout, or legacy unknown outcome) stops in `stuck` and requires an explicit resume (`POST /v1/sessions/{id}/executions/{turn}/{request}/resume`) or turn cancellation.
- Each workspace must run as a single active replica with coordinated storage ownership. Even with PostgreSQL, the server takes local OS filesystem locks (`<database_path>.lock` and `.submilli-storage.lock` files under `storage_dir`), which do not fence independent hosts sharing a remote PostgreSQL database. Runs wait for that single process to restart. Multi-node clustering, cross-host takeover, PostgreSQL advisory-lock fencing, native time-window permission rules, and undoing finished steps when a later step fails (sagas) are planned for later releases.

To put these controls to work, author default-deny rules and approval cards in [Permissions and approvals](/docs/agents/permissions-and-approvals/), check cloud storage and container settings in [Deploy in your cloud](/docs/agents/deploy-byoc/), or inspect Workspace MCP scope limits in [Workspace MCP tools](/docs/agents/reference/workspace-mcp/).
