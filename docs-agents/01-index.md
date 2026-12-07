---
title: "Submilli Agents"
description: "How Submilli Agents runs business agents under your rules with a learning loop, how it relates to open-source Submilli Runtime, and what ships in v0.1.50."
slug: ""
docType: explanation
product: agents
sidebar:
  label: "Overview"
  order: 1
hero:
  title: "Submilli Agents"
  tagline: >-
    Run business agents in a workspace where the runtime enforces your permission
    rules outside the model, learners propose reusable Functions from programs
    that worked, and admins review those proposals.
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
  contentHash: "9f8fbd2f48f05a3426a736b7e85fcf6fc5e2388612502266aa362c72d1335282"
  confirmedAt: "2026-12-07T15:00:00Z"
---

Submilli Agents runs business agents inside a workspace configured with your own model keys, APIs, and permission rules. For a task, the agent writes a TypeScript program and executes it inside a WebAssembly sandbox. The runtime checks each gated call outside the model, routes approval requests to people when rules ask for them, and saves the full session transcript.

After tasks run, learner agents review completed sessions and lift working code into reusable Functions for an admin to approve. Matching scheduled or webhook runs can then execute that approved Function without asking the agent's model to rewrite the script from scratch. Keeping permission rules and Function reuse in the same workspace means untrusted text in an email, ticket, or upload still hits the same access boundary, whether a run uses the model or approved code.

## What makes up a workspace

An installation of Submilli Agents is a workspace. On hosted cloud, each workspace sits at its own path such as `https://agents.submilli.ai/w/pied-piper/`. Organizations can also deploy a workspace in their own cloud account.

### Spaces and declarative resources

Each workspace is split into spaces, usually one per team or domain such as Pied Piper's billing or support group. Workspace admins configure shared global resources (model providers, models, Packages, outbound MCP servers, webhooks, OAuth providers, global secrets, and global volumes) and explicitly grant selected ones to each space. Space admins configure agents within their space's grants and cannot widen them.

Workspace configuration uses 27 YAML resource kinds under `agents.submilli.ai/v1`, including `Agent`, `Channel`, `Trigger`, `Function`, `Memory`, `Skill`, `Secret`, `Volume`, and access bindings. Every change creates an immutable revision that you can dry-run before applying through the Console, CLI, REST API, or [Workspace MCP](/docs/agents/workspace-mcp/).

### The Console and Space Map

The web Console is where you create agents, watch runs, and handle approvals.

You can draft a new agent in chat with the Submilli assistant, save credentials in masked forms, and preview a YAML dry run before anything is applied. Home and the Space Map show how triggers, channels, agents, and dependencies connect, alongside active sessions, spend, and open items. To debug a run, open Sessions, Track record, or Side by side for step-by-step code evidence, WebAssembly fuel, tokens, cost, and ratings. Reviewers handle pending permission asks under Approvals, inspect learner diffs under Learners, and edit Git-backed notes under Memory.

### Channels and triggers

Start agents through chat channels or automated triggers:

- Console chat opens direct conversations for signed-in users, with file uploads, image attachments, and cloud browser takeover when an agent drives a browser tab.
- Slack connects over Socket Mode without a public inbound webhook. It supports direct mentions, DMs, listen channels where an agent can stay quiet via `no_response`, Block Kit approval cards, and emoji reactions saved as session assessments.
- Embedded `useChat` places an agent inside your own web application using backend-issued `sct_` session tokens and per-channel CORS rules.
- Schedules, webhooks, and API triggers run agents on cron schedules, verified Linear or Google Cloud Pub/Sub events, or HTTP calls to `POST /v1/spaces/{space}/triggers/{name}/runs`.

### The learning loop

Agents can reuse approved code for recurring tasks instead of rewriting the same program on every run. Learner agents (Dreamers scoped to one agent, and Researchers scoped to a space) read completed transcripts, errors, and human assessments. They commit Git-backed `Memory` notes directly and open `Proposal` change sets for new `Function` resources, instruction edits, and trigger bindings. After an admin approves the proposal and the Function passes `trial` runs, an `active` Function handles bound triggers without calling the agent's model. If the Function fails or escalates an unmatched case, the node calls the agent's model to continue the run. See [How agents learn](/docs/agents/learning/).

### Permissions, approvals, and credentials

Each TypeScript program an agent writes compiles to WebAssembly and runs in its own sandbox with no direct network socket and no host filesystem access. Ordered per-caller rules on each `Agent` judge operations, resources, and arguments outside the model as `allow`, `deny`, `ask-human`, or `ask-admin`.

Stored credentials and OAuth tokens are encrypted with XChaCha20-Poly1305. Main-module code cannot call `secrets.get`; instead, `auth_proxy` adds declared secrets to authorized outbound requests, while permitted Package code can read its declared secrets. Ephemeral session secrets use a session-specific data key that is erased when the session ends. See [Security, permissions, and approvals](/docs/agents/security/) for the enforcement model and single-node recovery limits.

## Submilli Agents and open-source Submilli Runtime

Submilli Agents embeds open-source [Submilli Runtime](/docs/runtime/) in the same process. Both run agent-written TypeScript inside the WebAssembly sandbox and check calls with the same permission engine.

Choose between them based on whether you want a full workspace or a runtime for your existing framework.

| Dimension | Submilli Agents | Submilli Runtime |
| --- | --- | --- |
| Role | Commercial platform for running agents under your rules with a learning loop | Open-source runtime for code-mode agents (Apache-2.0): WebAssembly isolation, per-argument Blueprint permissions, durable execution, audit trail, and agentic standard library |
| Choose it when | You want a workspace for running agents, Console, channels, approvals queue, and learning loop without building them yourself | You keep an existing agent framework and want an isolated WebAssembly sandbox with Blueprint permissions |
| Models and tools | Bring your own model providers (Anthropic, OpenAI, OpenAI-compatible endpoints, Amazon Bedrock, Google Gemini, xAI), outbound Streamable HTTP MCP servers, and APIs | Bring your own model and agent framework (Vercel AI SDK, OpenAI Agents SDK, Claude Agent SDK, Mastra, Deep Agents, or custom HTTP and MCP) |
| Where rules live | Directly on each `Agent` within space grants set by a workspace admin, compiled into the runtime policy engine | In a standalone Blueprint file (`blueprint.yaml`) |
| Channels, triggers, and Console | Console chat, Slack, `useChat`, schedules, Linear and Google Cloud Pub/Sub webhooks, API triggers, and Workspace MCP | Not included (CLI, Rust crates, HTTP server, and inbound `/mcp/<blueprint>` endpoint) |
| Learning loop | Git-backed Memory, Skills, Functions, Dreamers, Researchers, and reviewed Proposals | Not included |
| Deployment | Hosted cloud at `agents.submilli.ai` or deployment in your cloud account | Self-hosted binary, container, or embedded Rust library |

Teams keeping their own agent framework (such as Vercel AI SDK, OpenAI Agents SDK, Claude Agent SDK, Mastra, or Deep Agents) can embed [Submilli Runtime](/docs/runtime/) to execute agent-written code under Blueprint rules, or call Submilli Agents through its API to run workflows defined in a workspace.

## Adopt one workflow at a time

You do not need to move an entire agent fleet at once. Pick one recurring or sensitive workflow first, such as Pied Piper's daily billing check or refund triage. Give it a space with its own provider keys and outbound MCP servers, then inspect its costs and approval history on live runs.

When an existing application needs to call that workflow, expose it as an API trigger (`kind: Trigger` with `spec.api`). Your backend starts a run with typed inputs and optional ephemeral session secrets using a space-scoped service account token, then polls run status and pending approvals over HTTP without moving other workflows into Submilli Agents.

## What ships in v0.1.50 and what is planned

| Area | Shipped in v0.1.50 | Planned, not in v0.1.50 |
| --- | --- | --- |
| Workspace provisioning | Dedicated hosted workspaces provisioned by the Submilli team, plus deployments in customer cloud accounts | Self-serve hosted workspace signup |
| Declarative control plane | 27 resource kinds (`agents.submilli.ai/v1`), immutable revisions, dry-run validation, Console, CLI, REST API, and Workspace MCP (15 tools across 5 scopes) | External identity-provider group claims in role bindings |
| Models and tools | Anthropic, OpenAI, OpenAI-compatible endpoints, Amazon Bedrock, Google Gemini, xAI, curated Packages, and outbound Streamable HTTP MCP servers | Outbound `stdio` MCP servers, MCP sampling, and MCP elicitation |
| Channels and triggers | Console chat (with S3 and GuardDuty uploads when configured, plus cloud browser takeover), Slack Socket Mode (listen channels, `no_response`, Block Kit approvals, emoji feedback), `useChat` (`sct_` tokens), cron schedules, Linear and Google Cloud Pub/Sub webhooks, and API triggers | `useChat` end-user JWT authentication, expression filtering on webhooks, and signed webhook callbacks or email reminders for API trigger waits |
| Learning loop | Git-backed `Memory` (`@submilli/memory`), Console Memory browser, `Skill` and `SkillRepository`, `Function` (`trial` runs with model review and `active` runs that can finish without the agent's model, with model fallback), Dreamers, Researchers, multi-document Proposals, and latest-run revert | Per-space or per-learner spend budgets, semantic search over Memory, per-end-user Memory, remote Git mirroring for Memory, and offline re-execution of past transcripts |
| Security and durability | Space grants, per-caller rules (`allow`, `deny`, `ask-human`, `ask-admin`), encrypted XChaCha20-Poly1305 vault, `auth_proxy`, per-user/per-session/shared OAuth, ephemeral `session` secrets, upload egress escalation, `submilli:human` questions (including Packages-only sensitive inputs), session transcripts and runtime audit records, and single-node durable crash recovery on SQLite or PostgreSQL | Workspace-wide admin console audit-log page, native time-window limits in permission rules, multi-node clustering and cross-host takeover, and undoing finished steps when a later step fails |

## Next steps

- Follow the [Quickstart](/docs/agents/quickstart/) to sign in to a workspace, build a billing-check agent with the Submilli assistant, and verify its first session.
- Connect your editor or terminal in [Connect Claude Code, Cursor, or Codex over Workspace MCP](/docs/agents/workspace-mcp/).
- Read [How agents learn](/docs/agents/learning/) to see how learners propose reusable Functions from programs that worked in completed runs.
- Read [Security, permissions, and approvals](/docs/agents/security/) for the permission, credential, and recovery architecture.
- Go to the [Submilli Runtime documentation](/docs/runtime/) if you want the open-source sandbox on its own.
