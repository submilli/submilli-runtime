---
title: "Security, permissions, and approvals"
description: "How Submilli Agents enforces permissions outside the model, stores credentials, handles untrusted uploads, routes approvals and questions, records audit evidence, and recovers from crashes."
slug: agents/security
docType: explanation
product: agents
sidebar:
  label: "Security and approvals"
  order: 5
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "27cdcf739489a1f6c1cb81481df0441c15c059b27f41f65cf1aba01b1578b858"
  confirmedAt: "2026-12-07T15:00:00Z"
---

Prompt instructions guide an agent, but they cannot enforce access limits. Any agent reading emails, support tickets, web pages, or uploaded files can run into hidden instructions aimed at misusing its tools. Submilli Agents moves permission checks, credential storage, and human approvals outside the model. Each TypeScript program an agent writes compiles to WebAssembly and runs in an isolated sandbox with no raw network socket. Main-module code cannot call `secrets.get`, while permitted Package code can read only its declared secrets.

Submilli Agents governs agents running inside Submilli workspaces. Organizations that also run coding agents or other software across employee laptops and servers use Submilli alongside fleet endpoint security tools rather than replacing them.

## Where permissions are enforced

The diagram below shows how programs running inside a Submilli Agents workspace reach external services through runtime permission checks.

```text
Submilli Agents workspace          Runtime boundary                                External APIs & data

  [ Model + generated TypeScript ] -> | Wasm sandbox (no raw sockets, fuel limits)  | -> Billing, CRM,
                                      | Configured permission rules (per argument)  |    Slack, Linear,
                                      | Auth proxy & XChaCha20-Poly1305 vault       |    Git, MCP servers,
                                      | MCP gateway (Streamable HTTP + OAuth 2.1)   |    and internal APIs
                                      | Configured malware scan & upload guard      |
                                      | Human & admin approvals (durable pause)     |
                                      | Audit trail & session transcripts           |
                                      | Durable execution (SQLite / PostgreSQL)     |
```

The runtime checks operations against your configured rules and pauses calls that require approval. Those checks enforce access limits; they do not decide whether an allowed operation is the right response to untrusted content.

## Space grants and per-caller agent rules

Authority in Submilli Agents works in two layers.

First, a workspace admin declares global models, Packages, outbound MCP servers, webhooks, OAuth providers, global secrets, and global volumes, then grants selected ones to each `Space`. A space admin configures agents within those grants and cannot expand them.

Second, each `Agent` lists ordered rules under `spec.permissions`. Submilli Agents does not use a standalone Blueprint file; instead, each agent's permission block compiles into the same semantic permission evaluator used for a Runtime [Blueprint](/docs/runtime/).

Rules are grouped by caller: `main` (model-generated TypeScript) and each attached Package (such as `@pied-piper/billing`). Each rule names a Capability, an optional filter over its arguments and session variables, and one of four actions (`allow`, `deny`, `ask-human`, or `ask-admin`). Calls that match no rule fall through to `permissions.default` (`deny` or `allow`).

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

When a session starts, the node pins the agent revision, space revision, Package commits, mounts, variables, and secret references for that session. Editing an agent does not quietly change an open session's rules, while live revocations (removing a space grant, deleting a secret, or disconnecting an OAuth account) apply at subsequent authorization checks.

Session variables are part of the authorization context because filters can reference `${vars.NAME}`. Console channels bind `identity` and `email` from verified OIDC sign-in claims and reject caller overrides. Embedded `useChat` and API trigger callers are trusted backends, so pass customer IDs from your own authenticated server state.

## Credential isolation and the encrypted vault

Stored `Secret` and `GlobalSecret` values, OAuth tokens, PKCE verifiers, and dynamic client registrations are encrypted with XChaCha20-Poly1305 under the node's vault key. Ephemeral session secrets use a separate session-specific data key. Resource API reads redact secret values.

Code accesses credentials through one of two separated paths, never both for the same caller:

- Main-module code cannot call `secrets.get`. Instead, `auth_proxy` adds declared secrets to authorized outbound HTTPS requests for one specific host (first match wins), using bearer or basic auth or `${secrets.NAME}` templates in headers or query parameters. Adding an `auth_proxy` rule never grants HTTP access by itself, so `http.*` permission rules still apply.
- Curated Package code reads its declared secrets with `secrets.get`, checked against that Package's own permission rules. `auth_proxy` does not inject credentials into Package requests.

Four credential patterns sit on top of this vault:

- Static secrets stored as space `Secret` or workspace `GlobalSecret` resources (or provisioned from operator environment variables or files).
- OAuth connections (`OAuthProvider`) bound per user (keyed by space, identity variable, and provider, reused across agents and channels in that space), per session (kept for one session across restarts), or as a shared OAuth secret managed by an admin. Refreshable tokens renew with a 60-second margin, and disconnecting deletes the local sealed tokens without revoking the grant at the external provider.
- Outbound MCP server OAuth (`mcp_oauth_secret`), scoped by MCP server, resource audience, and account owner so each integration uses its own authorization context.
- Ephemeral `session` secrets (`spec: { session: {} }`), which save nothing in the catalog. Whoever opens a Console chat, `useChat` session, or API trigger supplies the value at start time; the node seals it under the session data key and erases both value and key when the session closes or is deleted. Slack channels, schedule triggers, and webhook triggers cannot supply session secrets.

## Untrusted chat uploads and malware scanning

Attaching a file in Console chat initially puts only its metadata line in the prompt, naming its read-only path under `/attachments`, its kind and size, and the path to extracted text under `/attachments/.text/`. If the agent later reads the content through `read_attachment`, the runtime wraps the text in an `<untrusted_file>` tag with a random ID.

When malware scanning is enabled, S3-backed browser uploads use single-use presigned URLs (`If-None-Match: *`) and server-side header checks, and remain in `Checking` until AWS GuardDuty Malware Protection for S3 returns a verdict. Web pages, SVG images, scripts, and executables are refused regardless of declared content type.

Because attached files and inline images (PNG, JPEG, WebP, or GIF) can carry hidden instructions, sessions holding an upload or image add approval requirements for specified outbound operations. Calls that rules would otherwise allow to `http.post`, `http.put`, `http.patch`, `http.delete`, `http.request`, `git.push`, `ws.exchange`, `tools.call`, `agent.run`, or an outbound MCP server pause for a person to approve. This applies to both `main` and Packages, while existing `deny` rules stay denied. Because Git workers cannot pause for interactive consent, `git.push` is refused in sessions containing uploads or images.

## Approvals and structured human questions

Permission rules with `ask-human` or `ask-admin`, along with explicit calls to `ask()` from `submilli:human`, pause execution durably until a person answers or the timeout expires.

### How approvals are routed

Chat sessions route `ask-human` inline to whichever channel opened the thread: Console chat, `useChat`, or Slack (where full request details must fit the 100,000-byte UTF-8 limit for Block Kit approval cards). `ask-admin`, plus any `ask-human` fired during a schedule, webhook, or API trigger run, goes to the Console **Approvals** page (`Waiting on you`). Only a human holding `Approver`, `Space admin`, or `Workspace admin` can decide items in that queue; service accounts cannot.

Each approval covers one specific operation occurrence (`EffectId`) once, so repeating the call asks again. Wait time does not count against execution time, and deadlines default to 24 hours (`approval_timeout = 86400`, overridable per agent) without extending across restarts. A denial or timeout throws a catchable `PermissionDeniedError`, while approval resumes the paused program.

### Structured questions and sensitive inputs

Programs can import `ask` from `submilli:human` to ask for text input (with an optional `initial` value and UTF-16 `maxLength`) or single and multiple choices (with an optional `other` field). In Slack, choices appear as Block Kit buttons or menus and text questions accept thread replies.

Text questions support `sensitive: true` for one-time codes or temporary passwords with three guardrails:

- Only Packages may ask a `sensitive: true` question; calls from `main` are refused so a model cannot prompt directly for credentials.
- In Console chat and on the Approvals page, sensitive questions show a masked input field and collapse to `••••` after submission. The standard chat box stays disabled for that prompt (`answer_on_card`), and Slack refuses sensitive replies in threads, pointing the person to the Console instead.
- Sensitive answers are omitted from transcripts, call logs, and API readbacks. They are sealed beside the approval under a session data key and erased once the step is recorded or the run ends.

## Audit logging and session transcripts

Submilli records execution evidence in three places in v0.1.50:

- Session transcripts and step evidence in the Console and `read_transcript` keep pinned agent and space revisions, executed TypeScript source, Capability checks (allow, deny, and approval outcomes), WebAssembly fuel counts, token usage, and costs.
- Runtime audit records written by the embedded Submilli Runtime follow the logfmt audit schema (`submilli.audit/1`, configurable via `logging.audit.file` and `allows`). See the [Runtime audit trail reference](/docs/runtime/reference/audit-trail/) for exact record types and sensitive-data behavior.
- Workspace MCP tool audit events record the authenticated principal, OAuth application identity, tool name, and success status without logging tool arguments, tokens, transcript text, or volume contents.

A dedicated workspace-wide admin audit-log view in the Console is planned and does not ship in v0.1.50.

## Sign-in, roles, and Workspace MCP access

People sign in through configured OIDC identity providers matched by verified subject or unique verified email against an existing `User` resource. Unknown accounts receive HTTP `403`. Browser sessions use `HttpOnly`, `SameSite=Lax` cookies scoped to the workspace path so one browser can stay signed in to multiple workspaces.

Access uses fixed workspace and space roles bound through `ClusterRoleBinding` and `SpaceRoleBinding` documents:

| Scope | Roles |
| --- | --- |
| Workspace (`ClusterRoleBinding`) | `Workspace admin` (global providers, space grants, users, groups, and bindings) and `Workspace read only` (read workspace settings without edits) |
| Space (`SpaceRoleBinding`) | `Space admin`, `Space user`, `Approver`, `Space improver`, `Session assessor`, `Console user`, `Assistant user`, and `Trigger runner` |

Roles stay scoped to their job. Someone with `Approver` can decide pending items on the Console **Approvals** page without reading full transcripts, and `Trigger runner` lets a backend call API triggers without opening chat sessions.

Automated callers use space-scoped `ServiceAccount` records with expiring API tokens (`Authorization: Bearer sma_...`, stored hashed) or OIDC federation such as GitHub Actions. Coding agents connect over [Workspace MCP](/docs/agents/workspace-mcp/) using signed Ed25519 OAuth 2.1 access tokens (15-minute max lifetime) and rotating refresh tokens tied to the spaces and scopes you pick on the consent screen. Revoking a grant under **Connected applications** stops access on the next MCP request.

## Single-node durability and crash recovery

Durable execution is built into the runtime and workspace node. Agent runs survive server crashes and restarts without repeating finished steps. Runs paused on an approval, human question, or OAuth connection keep waiting across a restart, and active runs keep going if their client disconnects.

Single-node durability in v0.1.50 has these limits:

- A step cut off before recording its result can run again after a restart, so external side effects such as billing mutations or outbound messages must be safe to repeat.
- A run with an incomplete or incompatible execution can stop as `stuck` and require an explicit resume or cancellation from the session page or API.
- Each workspace runs as a single process holding an installation lock on SQLite or PostgreSQL, so runs wait for their own server to come back. The single-node recovery and ownership protocol is model-checked in TLA+. Cross-node clustering, automatic takeover across hosts, native time-window limits in permission rules, and undoing finished steps when a later step fails are planned, not shipped in v0.1.50.

## Next steps

- Follow the [Quickstart](/docs/agents/quickstart/) to watch a `default: deny` rule block an unauthorized HTTP request in Console chat.
- Connect your editor with scoped OAuth 2.1 tokens in [Connect Claude Code, Cursor, or Codex over Workspace MCP](/docs/agents/workspace-mcp/).
- See how approved Functions run under these same permission rules in [How agents learn](/docs/agents/learning/).
