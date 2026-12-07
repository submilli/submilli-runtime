---
title: "Submilli Agents"
description: "How Submilli Agents runs governed, self-improving business agents inside a workspace, how it relates to open-source Submilli Runtime, and what ships in v0.1.50."
slug: ""
docType: explanation
product: agents
sidebar:
  label: "Overview"
  order: 1
hero:
  title: "Submilli Agents"
  tagline: >-
    Run business agents inside a governed workspace where credentials stay
    sealed, permissions execute outside the model, and repeated work graduates
    into reviewed TypeScript code.
  actions:
    - text: Start the quickstart
      link: /docs/agents/quickstart/
      variant: primary
    - text: Connect Workspace MCP
      link: /docs/agents/workspace-mcp/
      variant: secondary
nextSteps:
  - agents/quickstart
  - agents/workspace-mcp
  - agents/learning
  - agents/security
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "e4b71d52fa0c6d9a6a945459b2edb9e07fdca8dbac2d69ef69a6dc599dad69cb"
  confirmedAt: "2026-12-07T13:00:00Z"
---

Submilli Agents is a control plane and execution container for business agents. Your agents run inside Submilli Agents, while the platform holds the credentials, checks permissions outside the model, routes approvals to people, records each session, and turns repeated work into reviewed TypeScript code.

Think of a workspace like a secure office building with a reception desk, locked file rooms, and a visitor log. Agents do useful work inside the building, while the doors, keys, and audit trail belong to the building itself. An agent never leaves with the master key or opens a room it was not granted.

Most teams start building agents by wiring an LLM directly to tool schemas inside an application loop. That setup works for a prototype, then hits two walls in production. First, the model pays tokens to re-derive the same multi-step workflow on each run, and small prompt changes create behavioral drift. Second, prompt instructions cannot stop an agent from crossing a boundary when it reads untrusted text from a ticket, email, or uploaded file. Submilli Agents addresses both problems inside one outer container.

## The pieces of a workspace

A Submilli Agents installation is called a workspace. On hosted cloud, each workspace runs at its own path, such as `https://agents.submilli.ai/w/pied-piper/`. Organizations can also self-host a workspace or deploy it in their own cloud account.

Five parts make up a workspace.

### Spaces and declarative resources

A workspace is divided into spaces, one per team or domain such as Pied Piper's billing or support operations. Workspace admins configure shared global resources (model providers, models, Packages, outbound MCP servers, webhooks, OAuth providers, global secrets, and global volumes) and explicitly grant selected ones to each space. Space admins build agents inside that ceiling and cannot expand their space's grants.

Configuration lives in 27 declarative YAML resource kinds under `agents.submilli.ai/v1`, including `Agent`, `Channel`, `Trigger`, `Function`, `Memory`, `Skill`, `Secret`, `Volume`, and access-control bindings. Each change is stored as an immutable revision and can be dry-run before applying through the Console, CLI, REST API, or [Workspace MCP](/docs/agents/workspace-mcp/).

### The Console and Space Map

The web Console is the shared operating surface for technical and non-technical teammates.

- The Submilli assistant helps you create and adjust agents through guided conversation, masked credential cards, and dry-run approval previews.
- Home and the Space Map show a space's triggers, channels, agents, and dependencies at a glance, alongside active sessions, costs, and items waiting for attention.
- Sessions, Track record, and Side by side display numbered execution steps, WebAssembly fuel counts, token and dollar costs, and human assessments across runs.
- Approvals, Learners, and Memory give reviewers dedicated queues for runtime permissions, learning proposals, and Git-backed agent notes.

### Channels and triggers

Agents work where your team already operates.

- Console chat gives signed-in users direct chat sessions with file uploads, image attachments, and live cloud browser takeover when an agent drives a browser session.
- Slack connects over Socket Mode with no public inbound webhook, supporting direct mentions, DMs, listen channels where agents stay quiet with `no_response`, Block Kit approval cards, and emoji feedback recorded as session assessments.
- Embedded `useChat` exposes an agent inside your own web application using backend-issued `sct_` session tokens and per-channel CORS rules.
- Schedules, webhooks, and API triggers start autonomous runs from cron expressions, verified Linear or Google Cloud Pub/Sub webhook deliveries, or on-demand HTTP requests (`POST /v1/spaces/{space}/triggers/{name}/runs`).

### The learning loop

Recurring agents do not need to pay a model to write the same orchestration program each morning. Offline learner agents (Dreamers for individual agents and Researchers for a space) inspect completed transcripts, failures, and feedback. Learners curate Git-backed `Memory` notes directly and open multi-document `Proposal` change sets for new `Function` resources, instruction edits, and trigger bindings. Once approved and verified on `trial`, an `active` Function runs a trigger directly with no call to the agent's model. When a new case or error appears, the agent's model steps in automatically to finish the run. See [How agents learn](/docs/agents/learning/) for the full lifecycle.

### Permissions, approvals, and the sealed vault

Each program an agent writes compiles to WebAssembly and runs in an isolated sandbox with no raw network socket and no direct credential access. Per-caller rules on each `Agent` evaluate operations, resources, and arguments outside the model as `allow`, `deny`, `ask-human`, or `ask-admin`. Stored credentials, OAuth tokens, and ephemeral session secrets stay sealed inside an XChaCha20-Poly1305 vault and never enter model context. See [Security, permissions, and approvals](/docs/agents/security/) for the enforcement model and single-node durability limits.

## Submilli Agents and open-source Submilli Runtime

Submilli Agents embeds open-source [Submilli Runtime](/docs/runtime/), the most complete and powerful open-source runtime for code-mode agents, directly in-process. Both products run agent-written TypeScript inside the same WebAssembly sandbox and enforce rules with the same semantic permission evaluator.

Choose between them based on the job your team wants to buy or build.

| Dimension | Submilli Agents | Submilli Runtime |
| --- | --- | --- |
| Role | Commercial platform for governed, self-improving business agents | The most complete and powerful open-source runtime for code-mode agents (Apache-2.0) |
| Buying job | Teams that want a control plane, Console, channels, approvals queue, and learning loop without building them in-house | Developers keeping an existing agent framework who want a governed TypeScript-to-WebAssembly sandbox |
| Bring-your-own stack | Bring your own LLM providers (Anthropic, OpenAI, OpenAI-compatible endpoints, Amazon Bedrock, Google Gemini, xAI), outbound Streamable HTTP MCP servers, and APIs | Bring your own LLM and agent harness (Vercel AI SDK, OpenAI Agents SDK, Claude Agent SDK, Mastra, Deep Agents, or custom MCP and HTTP) |
| Where rules live | Directly on each `Agent` inside space grants set by a workspace admin, compiled into the runtime policy engine | In a standalone Blueprint file (`blueprint.yaml`) |
| Channels, triggers, and Console | Console chat, Slack, `useChat`, schedules, Linear and Google Cloud Pub/Sub webhooks, API triggers, and Workspace MCP | Not included (exposes CLI, Rust crates, HTTP server, and inbound `/mcp/<blueprint>`) |
| Learning loop | Git-backed Memory, Skills, Functions, Dreamers, Researchers, and reviewed Proposals | Not included |
| Deployment | Hosted cloud at `agents.submilli.ai`, self-hosted, or BYOC in your own cloud account | Self-hosted binary, container, or embedded Rust library |

Teams that want to keep LangGraph, Vercel AI SDK, OpenAI Agents SDK, Claude Agent SDK, or Mastra as their agent orchestrator and only add a governed WebAssembly sandbox should use [Submilli Runtime](/docs/runtime/). Submilli Agents runs declarative `kind: Agent` definitions directly instead of wrapping a third-party orchestrator loop.

## Adopt one workflow at a time

You do not need to rewrite an existing agent fleet to adopt Submilli Agents. Pick one recurring or high-risk workflow first, such as Pied Piper's daily billing reconciliation or customer refund triage. Put it in a dedicated space with its own provider keys and outbound MCP servers, and measure cost and approval behavior on real traffic.

When an existing application or external orchestrator needs to call that workflow, expose it through an API trigger (`kind: Trigger` with `spec.api`). Your backend starts a governed run with typed inputs and optional ephemeral session secrets using a space-scoped service account token, then reads the run status and any pending human questions over HTTP while the rest of your stack stays untouched.

## What ships in v0.1.50 and what is planned

Submilli Agents documents shipped behavior separately from planned work so evaluators can verify what runs now.

| Area | Shipped in v0.1.50 | Planned, not in v0.1.50 |
| --- | --- | --- |
| Workspace provisioning | Dedicated hosted workspaces provisioned by the Submilli team, plus self-hosted and BYOC deployments | Self-serve hosted workspace signup |
| Declarative control plane | 27 resource kinds (`agents.submilli.ai/v1`), immutable revisions, dry-run validation, Console, CLI, REST API, and Workspace MCP (15 tools across 5 scopes) | External identity-provider group claims in role bindings |
| Models and tools | Anthropic, OpenAI, OpenAI-compatible endpoints, Amazon Bedrock, Google Gemini, xAI, curated Packages, and outbound Streamable HTTP MCP servers | Outbound `stdio` MCP servers, MCP sampling, and MCP elicitation |
| Channels and triggers | Console chat (with S3 and GuardDuty uploads and live cloud browser view), Slack Socket Mode (listen channels, `no_response`, Block Kit approvals, emoji feedback), `useChat` (`sct_` tokens), cron schedules, Linear and Google Cloud Pub/Sub webhooks, and API triggers | `useChat` end-user JWT authentication, expression filtering on webhooks, and signed webhook callbacks or email reminders for API trigger waits |
| Learning loop | Git-backed `Memory` (`@submilli/memory`), Console Memory browser, `Skill` and `SkillRepository`, `Function` (`trial` and `active` model-free trigger runs with automatic model fallback), Dreamers, Researchers, multi-document Proposals, and latest-run revert | Per-space or per-learner spend budgets, semantic search over Memory, per-end-user Memory, remote Git mirroring for Memory, automatic Function activation without admin proposal review, and offline re-execution of past transcripts |
| Security and durability | Space grants, per-caller rules (`allow`, `deny`, `ask-human`, `ask-admin`), sealed XChaCha20-Poly1305 vault, `auth_proxy`, per-user/per-session/shared OAuth, ephemeral `session` secrets, untrusted-upload egress escalation, `submilli:human` questions (including Packages-only sensitive inputs), session transcripts and runtime audit records, and single-node durable crash recovery on SQLite or PostgreSQL | Workspace-wide admin console audit-log page, native time-window limits in permission rules, multi-node clustering and cross-host takeover, and undoing finished steps when a later step fails |

## Next steps

- Follow the [Quickstart](/docs/agents/quickstart/) to sign in to a workspace, build a governed agent with the Console Assistant, and inspect its first session.
- Connect your IDE or terminal in [Connect Claude Code, Cursor, or Codex over Workspace MCP](/docs/agents/workspace-mcp/).
- Read [How agents learn](/docs/agents/learning/) to see how recurring work turns into reviewed TypeScript Functions.
- Read [Security, permissions, and approvals](/docs/agents/security/) for the full enforcement, credential, and recovery architecture.
- Go to the [Submilli Runtime documentation](/docs/runtime/) if you want the open-source sandbox on its own.
