---
title: "Security, permissions, and approvals"
description: "How Submilli Agents enforces permissions outside the model, isolates credentials in a sealed vault, guards untrusted uploads, routes approvals and questions, records audit evidence, and recovers from crashes."
slug: agents/security
docType: explanation
product: agents
sidebar:
  label: "Security and approvals"
  order: 5
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "2285170b2b73aee2ed2a95e8cd55bcaefda3c3682a3ba5e0ea1267c78e9d9b03"
  confirmedAt: "2026-12-07T13:00:00Z"
---

Prompt instructions guide an agent, but they cannot enforce security. Any agent that reads customer emails, support tickets, web pages, or uploaded files can encounter hidden instructions designed to divert its tools. Submilli Agents places authorization, credential storage, and human approvals outside the model. Each program an agent writes compiles to WebAssembly and runs in an isolated sandbox with no raw network socket and no direct access to secret values.

Submilli Agents governs agents running inside Submilli workspaces. For organizations that also run coding agents or other software across employee laptops and servers, Submilli complements fleet endpoint security tools instead of replacing them.

## Trust boundary architecture

Every outbound action passes left to right from an untrusted model and harness through the Submilli security boundary before reaching external APIs or data.

```text
Untrusted LLM & harness           Submilli security boundary                       External APIs & data
(Submilli Agents or BYO harness)
                                  +---------------------------------------------+
  [ Model + generated TS ] -----> | Wasm sandbox (no raw sockets, fuel limits)  | -----> Billing, CRM,
                                  | Default-deny policy engine (per argument)   |        Slack, Linear,
                                  | Auth proxy & XChaCha20-Poly1305 vault       |        Git, MCP servers,
                                  | MCP gateway (Streamable HTTP + OAuth 2.1)   |        and internal APIs
                                  | GuardDuty scan & untrusted-upload guard     |
                                  | Human & admin approvals (durable pause)     |
                                  | Durable audit trail & session transcripts   |
                                  | Durable execution (SQLite / PostgreSQL)     |
                                  +---------------------------------------------+
```

Because the boundary sits outside the model, prompt injection inside untrusted input cannot disable rules, read raw secrets, or bypass a required approval.

## Space grants and per-caller agent rules

Authority in Submilli Agents is enforced in two layers.

First, a workspace admin declares global models, Packages, outbound MCP servers, webhooks, OAuth providers, global secrets, and global volumes, then grants selected entries to each `Space`. A space admin can configure agents only inside those space grants and cannot expand them.

Second, each `Agent` defines ordered permission rules directly under `spec.permissions`. Submilli Agents does not use a standalone Blueprint file. Instead, each agent's permission block compiles into the same Submilli Runtime semantic permission engine used for a Runtime [Blueprint](/docs/runtime/).

Rules are organized by caller: `main` (model-generated TypeScript) and each selected Package (such as `@pied-piper/billing`). Each rule names a Capability, an optional filter over its arguments and session variables, and one of four actions (`allow`, `deny`, `ask-human`, or `ask-admin`). Unmatched calls fall through to `permissions.default` (`deny` or `allow`).

```yaml
spec:
  variables:
    customerId:
      required: true
  permissions:
    default: deny
    main:
      - capability: http.get
        filter: 'host == "billing.pied-piper.example"'
        action: allow
      - capability: http.post
        filter: 'host == "billing.pied-piper.example"'
        action: ask-human
    "@pied-piper/billing":
      - capability: pied-piper.com/listCharges
        filter: customerId == ${vars.customerId}
        action: allow
  execution:
    approval_timeout: 2h
```

When a session opens, the node pins the agent revision, space revision, Package commits, mounts, variables, and secret references for the life of that session. Editing an agent does not silently alter an open session's rules, while live revocations (removing a space grant, deleting a secret, or disconnecting an OAuth account) take effect immediately.

Note the trust boundary for session variables. Filters can reference `${vars.NAME}`, so whoever opens a session supplies part of its authorization context. Console channels bind the agent's `identity` and `email` variables from verified OIDC login claims and reject caller overrides. Embedded `useChat` and API trigger callers are trusted backends, so supply customer IDs from your own authenticated server state.

## Credential isolation and the sealed vault

Stored `Secret` and `GlobalSecret` values, OAuth tokens, PKCE verifiers, dynamic client registrations, and ephemeral session secrets are sealed with XChaCha20-Poly1305 under the node's vault key. Raw credential values never appear in resource API responses, session transcripts, model context, or logs.

Credentials reach code through two strictly separated mechanisms, never both for the same caller:

- For `main`, `auth_proxy` injects declared secrets into outbound HTTPS requests targeting one specific host (first match wins), using bearer or basic `auth` or `${secrets.NAME}` templates in headers or query parameters. Authentication never grants HTTP permission on its own, so `http.*` rules still apply. Calls to `secrets.get` from `main` are refused.
- For Packages, curated Package code reads declared secrets via `secrets.get`, governed by the Package's own permission rules. `auth_proxy` never injects credentials into Package requests.

Submilli Agents supports four credential patterns on top of that vault:

- Static secrets stored as space `Secret` or workspace `GlobalSecret` resources (or provisioned from operator environment variables or files).
- OAuth connections (`OAuthProvider`) bound per user (keyed by space, identity variable value, and provider, reused across agents and channels in that space), per session (scoped to one session across restarts), or as a shared OAuth secret managed by an admin. Refreshable access tokens renew on demand with a 60-second margin. Disconnecting removes local sealed tokens immediately without revoking the grant at the external provider.
- Outbound MCP server OAuth (`mcp_oauth_secret`), isolated by MCP server, resource audience, and account owner so tokens cannot leak across integrations.
- Ephemeral `session` secrets (`spec: { session: {} }`), which store no value in the catalog. The caller opening a Console chat, `useChat` session, or API trigger run supplies the value at start time. The node seals it under a session-specific data key and erases both the value and key when the session closes or is deleted. Slack channels, schedule triggers, and webhook triggers cannot supply session secrets.

## Untrusted chat uploads and malware scanning

Files attached in Console chat never enter the model's prompt directly. The model receives only one metadata line per file naming its read-only path under `/attachments`, its kind and size, and the path to extracted text under `/attachments/.text/`. Text read into context through `read_attachment` is wrapped in an `<untrusted_file>` label carrying a random ID that the file's contents cannot close.

On hosted and S3-backed deployments, browser uploads use single-use presigned URLs (`If-None-Match: *`), server-side header verification, and AWS GuardDuty Malware Protection for S3 (`GuardDutyMalwareScanStatus`). Uploaded files stay in a `Checking` state until the scan verdict arrives, and web pages, SVG images, scripts, and executables are refused regardless of declared type.

Because attached files and inline images (PNG, JPEG, WebP, or GIF) can carry hidden prompt-injection instructions, Submilli Agents applies an automatic egress guard. Once a session holds an uploaded file or any message carrying an image, any call that rules would otherwise allow to `http.post`, `http.put`, `http.patch`, `http.delete`, `http.request`, `git.push`, `ws.exchange`, `tools.call`, `agent.run`, or an outbound MCP server asks a person for approval first. This escalation applies to `main` and to Packages, while existing `deny` rules remain `deny`. Because Git workers cannot pause for interactive consent, `git.push` is refused in sessions containing uploads or images.

## Approvals and structured human questions

Permission rules with `ask-human` or `ask-admin`, plus explicit calls to `ask()` from `submilli:human`, pause program execution durably until a person decides or the deadline expires.

### How approvals are routed

- In a chat session, `ask-human` routes inline to whichever channel opened the conversation, whether Console chat, Slack (Block Kit approval cards up to 100,000 UTF-8 bytes of rendered details so arguments are never truncated to fit), or `useChat`.
- `ask-admin`, and any `ask-human` triggered during an autonomous schedule, webhook, or API trigger run, routes to the Console **Approvals** page (`Waiting on you`). Decisions there require a human holding the `Approver`, `Space admin`, or `Workspace admin` role. Service accounts cannot decide requests in the Approvals queue.

Each approval authorizes one specific operation occurrence (`EffectId`) once. Repeating the operation asks again. Waiting does not consume program execution time, and deadlines default to 24 hours (`approval_timeout = 86400`, overridable per agent) without extending across restarts. Denial or expiry throws a catchable `PermissionDeniedError`, while approval resumes the paused program automatically.

### Structured questions and sensitive inputs

Programs can import `ask` from `submilli:human` to request text input (with an optional suggested `initial` answer and UTF-16 `maxLength` limit) or single and multiple choices (with an optional `other` text field). In Slack, choices render as Block Kit buttons or menus and text questions accept thread replies.

Text questions accept a `sensitive: true` flag for one-time codes or temporary passwords, subject to strict boundaries:

- Only Packages may ask a `sensitive: true` question. Calls from `main` are refused so a model cannot prompt a user for credentials directly.
- In Console chat and on the Approvals page, sensitive questions render a masked one-time-code input field and collapse to `••••` once answered. The regular chat composer stays blocked for sensitive questions (`answer_on_card`), and Slack refuses sensitive replies in threads, instructing the user to answer in the Console instead.
- Sensitive answers stay out of transcripts, call logs, and API readbacks. They are sealed beside the approval under a session data key and erased once the runtime records the step or the execution ends.

## Audit logging and session transcripts

Submilli records execution evidence at three layers in v0.1.50 without logging secret values or sensitive answers:

- **Session transcripts and step evidence:** Every session in the Console and `read_transcript` records pinned agent and space revisions, executed TypeScript source, Capability checks (allow, deny, and approval outcomes), WebAssembly fuel counts, token usage, and costs.
- **Runtime audit records:** The embedded Submilli Runtime writes structured JSON audit events for every Capability decision, compilation, execution start, and completion. See the [Runtime audit trail reference](/docs/runtime/reference/audit-trail/) for field schemas.
- **Workspace MCP tool audit events:** Calls through [Workspace MCP](/docs/agents/workspace-mcp/) record the authenticated principal, OAuth application identity, tool name, and success status without logging tool arguments, tokens, transcript text, or volume contents.

A dedicated workspace-wide admin audit-log view in the Console is planned work and does not ship in v0.1.50.

## Identity, RBAC, and Workspace MCP access

People authenticate through configured OIDC identity providers matched by verified subject or unique verified email to an existing `User` resource. Unknown accounts are refused with HTTP `403`. Browser apps sign in through the node and receive `HttpOnly`, `SameSite=Lax` cookies scoped to the workspace path.

Authorization uses fixed workspace and space roles assigned through `ClusterRoleBinding` and `SpaceRoleBinding` documents:

| Scope | Roles |
| --- | --- |
| Workspace (`ClusterRoleBinding`) | `Workspace admin` (global providers, space grants, users, groups, and bindings) and `Workspace read only` (read workspace settings without changes) |
| Space (`SpaceRoleBinding`) | `Space admin`, `Space user`, `Approver`, `Space improver`, `Session assessor`, `Console user`, `Assistant user`, and `Trigger runner` |

Roles stay narrowly scoped. For example, `Approver` lets a reviewer decide pending requests on the Console **Approvals** page without gaining access to full session transcripts, and `Trigger runner` lets a service account invoke API triggers without opening arbitrary interactive sessions.

Machines authenticate as space-scoped `ServiceAccount` principals using expiring API tokens (`Authorization: Bearer sma_...`, stored hashed) or OIDC federation (such as GitHub Actions). External coding agents connect over [Workspace MCP](/docs/agents/workspace-mcp/) using audience-bound Ed25519 OAuth 2.1 tokens (at most 15 minutes), rotating refresh tokens, explicit space and scope consent, and instant revocation under **Connected applications**.

## Single-node durability and crash recovery

Durable execution is built into the runtime and workspace node. Agent runs survive server crashes and restarts. Finished steps are not repeated, so a run continues from its durable journal where it stopped. A run waiting on an approval, a human question, or an OAuth connection keeps waiting through a restart, and a run keeps going even if its client disconnects.

Be clear on three boundaries of single-node durability in v0.1.50:

- A step cut off before recording its result can run again after a restart, so external side effects such as billing mutations or outbound messages must be safe to repeat.
- A run with an incomplete or incompatible execution can stop as `stuck` and require an explicit resume or cancellation from the session page or API.
- Each workspace runs as a single process with an installation lock against SQLite or PostgreSQL. Runs wait for their own server to come back after a restart. The single-node recovery and ownership protocol is model-checked in TLA+. Cross-node clustering, automatic takeover across hosts, native time-window limits in permission rules, and undoing finished steps when a later step fails are planned work, not shipped in v0.1.50.

## Next steps

- Follow the [Quickstart](/docs/agents/quickstart/) to watch a `default: deny` rule block an unauthorized request in Console chat.
- Connect your editor with scoped OAuth 2.1 tokens in [Connect Claude Code, Cursor, or Codex over Workspace MCP](/docs/agents/workspace-mcp/).
- Learn how reviewed Functions execute inside these same permission boundaries in [How agents learn](/docs/agents/learning/).
