---
title: "Submilli Agents"
description: "How Submilli Agents runs business agents under your rules with a learning loop, how it relates to open-source Submilli Runtime, and what ships in v0.1.54."
slug: ""
docType: explanation
product: agents
sidebar:
  label: "Overview"
  order: 1
hero:
  title: "Submilli Agents"
  tagline: >-
    Run business agents in a workspace where the runtime checks your permission
    rules outside the model, learners turn working programs into reusable
    Functions, and admins review proposed changes before they run.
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
  contentHash: "a24e54de78deffeebdba04652d93c56dba03a96b0bfdfe866323948bf998cec5"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

Submilli Agents runs your agents inside a managed workspace using your model keys, your APIs, and your permission rules. For a task, the agent writes TypeScript and runs it in a WebAssembly sandbox. The runtime checks gated calls outside the model, stops for a person's answer when a rule asks for consent, and saves the transcript.

After sessions finish, learner agents look at what worked and extract repeatable TypeScript into reusable Functions. A Space admin reviews each Proposal before anything applies. Once an approved Function passes trial runs, scheduled, webhook, or API triggers run that code straight away without asking the agent's model to write the script again. Permission rules apply to both model-written code and approved Functions, so hostile text in an email, ticket, or upload still meets the same access check.

## Inside a workspace

An installation of Submilli Agents is called a workspace. Hosted workspaces live under a dedicated path such as `https://agents.submilli.ai/w/pied-piper/`, and teams on Enterprise can also deploy a workspace inside their own cloud account.

<img class="doc-diagram doc-diagram-dark" src="/docs/diagrams/agents-topology-dark.svg" alt="Submilli Agents workspace topology diagram showing inbound channels, triggers, and Workspace MCP feeding governed Spaces with Agents, Functions, Learners, and approvals, connecting outbound to Packages, MCP servers, internal APIs, Volumes, and Git Memory." />
<img class="doc-diagram doc-diagram-light" src="/docs/diagrams/agents-topology-light.svg" alt="Submilli Agents workspace topology diagram showing inbound channels, triggers, and Workspace MCP feeding governed Spaces with Agents, Functions, Learners, and approvals, connecting outbound to Packages, MCP servers, internal APIs, Volumes, and Git Memory." />

### Spaces and declarative YAML

A workspace is divided into Spaces, usually organized around a team or workflow such as Pied Piper's billing or support group. Authority is split across two layers. Workspace admins configure shared global resources (model providers, models, embedding models, typed TypeScript Packages, outbound MCP servers, webhooks, OAuth providers, skill repositories, global secrets, and global volumes) and grant chosen items to specific Spaces. Space admins build agents inside those grants and cannot widen them.

Configuration lives in 27 declarative YAML resource kinds under `agents.submilli.ai/v1`. Applying a change stores an immutable revision, and you can dry-run a YAML stream before anything changes through the Console, CLI, [HTTP API](/docs/agents/reference/api/), or [Workspace MCP](/docs/agents/workspace-mcp/). See the [Resources reference](/docs/agents/reference/resources/) for the full list of shipped kinds.

### Console, Space map, and session review

Teams use the web Console to build agents, track costs, and review open work. Signing in opens **Submilli assistant** (`/`), where you can describe a new agent in chat, store credentials in masked secret forms, and preview a server-side dry run before applying YAML. Space admins can also use the step-by-step agent creation form from **Agents** -> **Create an agent**.

When you open a Space, **Home** brings together recent runs, spend, and open items under **Needs attention** (pending approvals, Proposals, and invalid agents). The **Map of `<space>`** view graphs connections from channels and triggers to each agent. On an agent's **Activity** tab, you can read any transcript, look at how revisions trend over time in **Track record**, or compare two individual runs in **Side by side**.

### Channels and triggers

Use a Channel for ongoing back-and-forth conversations, and use a Trigger when you want a fresh autonomous run.

- Console chat handles signed-in staff conversations. Users can attach files or paste images, and take over the live cloud browser if the agent is using a browser Package.
- Slack connects over Socket Mode, so you do not have to expose a public inbound webhook. Mention the bot in an allowed channel, message it in a DM, or wire a listen channel where it stays quiet using `no_response`. Approvals appear as Block Kit cards, masked prompts open private modals, and emoji reactions count as session feedback.
- Embedded `useChat` (the Vercel AI SDK streaming chat protocol) puts an agent inside your own web app using backend-issued `sct_` session tokens and per-channel `allowed_origins` CORS settings.
- Schedules, Linear and Google Cloud Pub/Sub webhooks, and HTTP API triggers start autonomous runs on a cron schedule, an inbound event, or an API call from your backend.

See [Channels and triggers](/docs/agents/channels-and-triggers/) to set up any of these entry points.

### The learning loop

Chat and autonomous agents you create start with learning enabled by default. Learner agents read finished transcripts, errors, and human ratings. For an autonomous agent, its learner commits notes to a Git-backed `Memory` and opens `Proposal` diffs for new Functions, prompt edits, or trigger bindings. A chat agent's learner proposes Functions and prompt edits without writing to Memory. At the Space level, a Researcher looks across all agents in the Space and can propose shared Skills (reusable instruction bundles), cross-agent Functions, or new agents.

Nothing in a Proposal changes a live agent until a Space admin reviews the diff and approves it under **Proposals**. Approved Functions begin in `trial`, so the agent's model still verifies the output on live runs. After clean trial runs pass, an `active` Function runs bound triggers without calling the agent's model. If the code throws an error, hits a limit, or calls `escalate(reason)`, the node hands the turn back to the agent's model. Read [How agents learn](/docs/agents/learning/) for the full design, or [Review learned Functions](/docs/agents/review-learned-functions/) for the admin workflow.

### Isolation, permissions, and secrets

Each program an agent writes compiles to WebAssembly and runs inside a sandbox with no raw network socket and no host filesystem access. Ordered per-caller rules on the `Agent` (`main` for code the agent writes, plus each attached Package) judge Capabilities and argument filters outside the model as `allow`, `deny`, `ask-human`, or `ask-admin`.

Stored secrets and OAuth tokens are sealed with XChaCha20-Poly1305. Model-written code in `main` cannot call `secrets.get` and authenticates outbound HTTPS requests through server-side `auth_proxy` rules that attach headers outside the sandbox. Attached Packages read declared secrets via `secrets.get` under their own rules and do not receive `auth_proxy` headers. Ephemeral `session` secrets use a per-session data key that is erased when the session closes. Read [Security architecture](/docs/agents/security/) for the full boundary and single-node durability model.

## Submilli Agents vs. open-source Submilli Runtime

<img class="doc-diagram doc-diagram-dark" src="/docs/diagrams/two-products-foundation-dark.svg" alt="Two products built on one execution foundation where Submilli Agents embeds open-source Submilli Runtime and adds Console, the Space map, Approvals, Channels, Workspace MCP, and the learning loop." />
<img class="doc-diagram doc-diagram-light" src="/docs/diagrams/two-products-foundation-light.svg" alt="Two products built on one execution foundation where Submilli Agents embeds open-source Submilli Runtime and adds Console, the Space map, Approvals, Channels, Workspace MCP, and the learning loop." />

Submilli Agents embeds open-source [Submilli Runtime](/docs/runtime/) in the same server binary. Both execute agent-written TypeScript in a WebAssembly sandbox under the same semantic permission evaluator. Choose the product that matches how you run your agents.

| Dimension | Submilli Agents | Submilli Runtime |
| --- | --- | --- |
| Role | Hosted and Enterprise platform for running agents under your rules with a learning loop | Open-source Apache-2.0 runtime for code-mode agents |
| Best fit when | You want a full workspace with Console, channels, triggers, approvals queue, and learning without building control-plane software yourself | You keep an existing agent framework and want WebAssembly sandboxing, per-argument Blueprint rules, and durable execution |
| Models and tools | Bring your own providers (Anthropic, OpenAI, OpenAI-compatible endpoints, Amazon Bedrock, Google Gemini, xAI), curated Packages, and outbound Streamable HTTP MCP servers | Bring your own model and harness (Vercel AI SDK, OpenAI Agents SDK, Claude Agent SDK, Mastra, Deep Agents, or custom HTTP and MCP) |
| Where rules live | Directly on each `Agent` (`spec.permissions`) inside Space grants set by a workspace admin | In a standalone Blueprint file (`blueprint.yaml`) |
| Channels, triggers, and Console | Console chat, Slack, `useChat`, schedules, Linear and Google Cloud Pub/Sub webhooks, API triggers, and Workspace MCP | Not included (CLI, Rust crates, HTTP server, and inbound `/mcp/<blueprint>`) |
| Learning loop | Git-backed Memory, Skills, Functions, Learners, Researchers, and reviewed Proposals | Not included |
| Deployment | Hosted cloud at `agents.submilli.ai` or deployment in your own cloud account | Self-hosted binary, container, or embedded Rust library |

Teams keeping an external agent framework can embed [Submilli Runtime](/docs/runtime/) directly, or call a workflow in Submilli Agents over its [HTTP API trigger endpoint](/docs/agents/channels-and-triggers/#call-an-agent-from-your-backend-with-an-api-trigger).

## Start with one workflow

You do not have to move an existing fleet of agents all at once. Pick one recurring or permission-sensitive workflow first, such as Pied Piper's daily billing anomaly check or refund review. Put it in a dedicated Space with its own provider keys, outbound MCP servers, and approval rules, then watch real runs in the Console.

When an existing application needs to call that workflow, expose it as an API trigger (`kind: Trigger` with `spec.api`). Your backend starts runs with typed inputs, an `Idempotency-Key` header, and optional ephemeral `session` secrets, then polls run status and pending questions over HTTP while leaving the rest of your stack untouched.

## What ships in v0.1.54 and what is planned

| Area | Shipped in v0.1.54 | Planned |
| --- | --- | --- |
| Workspace provisioning | Dedicated hosted workspaces provisioned by the Submilli team, plus self-hosted container and cloud deployments | Self-serve hosted workspace signup and turnkey BYOC Terraform modules or Helm charts |
| Control plane and Workspace MCP | 27 YAML resource kinds (`agents.submilli.ai/v1`), immutable revisions, dry runs, Console, CLI, REST API, and Workspace MCP with 31 tools across 10 OAuth scopes (including delegated `useChat`, API triggers, proposal review, and `access:manage`) | External identity-provider group claims in role bindings |
| Models and tools | Anthropic, OpenAI, OpenAI-compatible endpoints, Amazon Bedrock, Google Gemini, xAI, embedding providers, GitHub-backed Packages, and outbound Streamable HTTP MCP servers (`@mcp/<alias>`) | Outbound `stdio` MCP servers, MCP resources, sampling, and elicitation |
| Channels and triggers | Console chat (with S3 and GuardDuty uploads when configured, plus live cloud browser view), Slack Socket Mode (listen channels, Block Kit approvals, private modals, emoji reactions), `useChat` (`sct_` tokens and `allowed_origins`), cron schedules, Linear and Google Cloud Pub/Sub webhooks, and API triggers | `useChat` end-user JWT authentication, webhook expression filters, outbound signed callback delivery worker, and email reminders for pending waits |
| Learning loop | Default-on learning (`spec.learning`), Git-backed `Memory`, `Skill` and `SkillRepository`, `Function` (`trial`, `active`, `deprecated`, `invalid`), Learners, Researchers, Proposals, **Track record**, **Side by side**, and **Revert run** | Per-space spend budgets, semantic search over Memory, per-end-user Memory, remote Git mirroring, and offline transcript replay |
| Security and durability | Space grants, per-caller rules, XChaCha20-Poly1305 vault, `auth_proxy`, OAuth bindings, ephemeral `session` secrets, upload escalation, `submilli:human` questions, SQL transcripts, and single-node crash recovery on SQLite or PostgreSQL | Workspace-wide admin audit view and SIEM logfmt sink, AWS KMS vault key rotation, native time-window limits, multi-node clustering, and sagas |

## Next steps

- Run your first sandboxed agent in the [Quickstart](/docs/agents/quickstart/).
- Connect Codex, Claude Code, or Cursor in [Workspace MCP](/docs/agents/workspace-mcp/).
- Wire Slack, webhooks, schedules, or API calls in [Channels and triggers](/docs/agents/channels-and-triggers/).
- Read [How agents learn](/docs/agents/learning/) and [Security architecture](/docs/agents/security/) to examine the internals.
- Switch to [Submilli Runtime](/docs/runtime/) if you want the open-source sandbox inside your own agent framework.
