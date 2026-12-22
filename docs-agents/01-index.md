---
title: "Submilli Agents"
description: "How Submilli Agents learns from completed runs, applies your permission rules, and builds on open-source Submilli Runtime."
slug: ""
docType: explanation
product: agents
sidebar:
  label: "Overview"
  order: 1
hero:
  title: "Submilli Agents"
  tagline: >-
    Business agents learn from completed runs. A Space admin reviews proposed
    code before it runs. Reusing tested code can cut model calls, time, and cost.
    The runtime checks actions against your rules outside the model.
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
---

When an agent repeats a task, such as adding up invoices, a learner can propose saving the working TypeScript as a Function. After a Space admin approves the change, the agent's model checks the results of live trial runs. Once the Function is active, a schedule can run it directly. Errors and cases the Function escalates go back to the model.

Chat starts with the agent's model, which can call Functions. A Function can also call a smaller model if your rules allow it.

Submilli Agents runs both learned Functions and newly written code in a WebAssembly sandbox. The runtime checks gated calls against your permission rules, pauses for approval when required, and saves a transcript.

Submilli sets up hosted workspaces. [Request a workspace](https://submilli.ai/contact/) or [see pricing](https://submilli.ai/pricing/).

## Inside a workspace

An installation of Submilli Agents is called a workspace. Hosted workspaces live under a dedicated path such as `https://agents.submilli.ai/w/pied-piper/`, and teams on Enterprise can also deploy a workspace inside their own cloud account.

<figure class="doc-diagram-figure">
  <button type="button" class="doc-diagram-trigger" aria-label="View Submilli Agents workspace topology diagram full size">
    <img class="doc-diagram doc-diagram-dark" src="/docs/diagrams/agents-topology-dark.svg" alt="Submilli Agents workspace topology diagram showing control plane, inbound channels and triggers feeding governed Spaces with Agents, Functions, Learners, and approvals, connecting outbound to Packages, MCP servers, internal APIs, Volumes, Git Memory, transcripts, and vault." />
    <img class="doc-diagram doc-diagram-light" src="/docs/diagrams/agents-topology-light.svg" alt="Submilli Agents workspace topology diagram showing control plane, inbound channels and triggers feeding governed Spaces with Agents, Functions, Learners, and approvals, connecting outbound to Packages, MCP servers, internal APIs, Volumes, Git Memory, transcripts, and vault." />
    <span class="doc-diagram-hint" aria-hidden="true">Expand diagram</span>
  </button>
  <details class="doc-diagram-summary">
    <summary>Diagram summary</summary>
    <ul>
      <li><strong>Control plane:</strong> Web Console, Assistant, CLI, and Workspace MCP (OAuth 2.1, dry-run) for Codex, Claude Code, and Cursor.</li>
      <li><strong>Inbound entry points:</strong> Console chat, Slack Socket Mode, embedded <code>useChat</code>, cron schedules, Linear and Pub/Sub webhooks, and HTTP API triggers.</li>
      <li><strong>Governed Space:</strong> Agents and approved Functions run inside a WebAssembly sandbox alongside Learners, Proposals, and the Approvals queue, bounded by Workspace-granted resources, permission rules, and <code>auth_proxy</code>.</li>
      <li><strong>Outbound tools and storage:</strong> GitHub-pinned Packages, outbound Streamable HTTP MCP servers, HTTPS internal and SaaS APIs, Volumes and Git Memory, and SQL transcripts plus the XChaCha20-Poly1305 vault.</li>
    </ul>
  </details>
</figure>

### Spaces and declarative YAML

A workspace is divided into Spaces, usually organized around a team or workflow such as Pied Piper's billing or support group. Workspace admins configure shared global resources (model providers, models, Packages, outbound MCP servers, webhooks, OAuth providers, skill repositories, global secrets, and global volumes) and grant chosen items to specific Spaces. Space admins build agents inside those grants and cannot widen them.

Configuration lives in declarative YAML resources under `agents.submilli.ai/v1`. Applying a change stores an immutable revision. To preview a YAML stream without changing anything, use Console **Review**, Workspace MCP `dry_run_resources`, or `POST /v1/documents?dry_run=true`. Direct YAML stream apply (including `submilli-agents apply`) evaluates documents in order and can persist earlier accepted documents even when a later document is rejected. See the [Resources reference](/docs/agents/reference/resources/) for the list of kinds.

### Console, Space map, and session review

Use the Console to configure agents, watch spend, and inspect runs. With chat access in `system-assistant`, you can describe an agent to **Submilli assistant**, enter keys in masked fields, and review a dry run before applying changes. See [Troubleshooting sign-in](/docs/agents/quickstart/#troubleshooting-sign-in) if chat does not open.

From the Space home page you can see recent runs, spend, and open items needing attention (approvals, Proposals, and invalid agents). The Space map plots which channels and triggers feed each agent. Open an agent's **Activity** tab to read transcripts, check revision trends in **Track record**, or line up two sessions in **Side by side**.

### Channels and triggers

Use a `Channel` for chat conversations and a `Trigger` for autonomous runs:

- Console chat for signed-in staff, supporting file uploads, pasted images, and browser takeover when a browser Package is attached.
- Slack over outbound Socket Mode, supporting mentions, DMs, listen channels (`no_response`), Block Kit approval cards, private modals, and emoji ratings.
- Embedded `useChat` streaming into your own web app over the Vercel AI SDK protocol with backend-issued `sct_` tokens and per-channel `allowed_origins`.
- Cron schedules, Linear or Google Cloud Pub/Sub webhooks, and HTTP API triggers for fresh autonomous runs.

See [Channels and triggers](/docs/agents/channels-and-triggers/) for setup and verification.

### The learning loop

New chat and autonomous agents start with learning enabled by default, and the server attempts to provision a companion Learner (provisioning can be skipped with a warning if, for example, the Space has no unambiguous default model or a resource name conflicts). Learner agents inspect finished transcripts, errors, and human ratings, commit notes directly to a Git-backed `Memory` for autonomous agents before any Proposal approval, and open `Proposal` diffs for new Functions, prompt edits, or trigger bindings. A Space-level Researcher looks across agents in a Space and can propose shared Skills, cross-agent Functions, or new agents.

A Space admin reviews proposed changes to code, agents, Skills, and triggers under **Proposals**. Memory commits are separate. [Revert run](/docs/agents/review-learned-functions/#roll-back-a-function-or-revert-a-learner-run) can undo the latest closed learner run under limited conditions. See [How agents learn](/docs/agents/learning/) for trial runs, activation, and fallback.

### Isolation, permissions, and secrets

Each program an agent writes compiles to WebAssembly inside a sandbox with no raw network socket and no host filesystem access. Ordered per-caller rules on the `Agent` (`main` plus each attached Package) judge Capabilities and argument filters outside the model as `allow`, `deny`, `ask-human`, or `ask-admin`.

Stored secrets and OAuth tokens are sealed with XChaCha20-Poly1305. Code in `main` cannot call `secrets.get` and authenticates outbound HTTPS through server-side `auth_proxy` rules. Attached Packages read declared secrets via `secrets.get` under their own rules. Ephemeral `session` secrets use a per-session data key erased on close. Read [Security architecture](/docs/agents/security/) for the full boundary and durability model.

## Submilli Agents vs. open-source Submilli Runtime

<figure class="doc-diagram-figure">
  <button type="button" class="doc-diagram-trigger" aria-label="View two products on one execution foundation diagram full size">
    <img class="doc-diagram doc-diagram-dark" src="/docs/diagrams/two-products-foundation-dark.svg" alt="Two products built on one execution foundation where Submilli Agents embeds open-source Submilli Runtime in-process and adds Console, the Space map, Workspace MCP, Channels and triggers, Approvals, Vault, and the learning loop, while standalone Submilli Runtime offers WebAssembly isolation, Blueprint permission rules, durable execution, Packages, and optional standalone Runtime audit logging." />
    <img class="doc-diagram doc-diagram-light" src="/docs/diagrams/two-products-foundation-light.svg" alt="Two products built on one execution foundation where Submilli Agents embeds open-source Submilli Runtime in-process and adds Console, the Space map, Workspace MCP, Channels and triggers, Approvals, Vault, and the learning loop, while standalone Submilli Runtime offers WebAssembly isolation, Blueprint permission rules, durable execution, Packages, and optional standalone Runtime audit logging." />
    <span class="doc-diagram-hint" aria-hidden="true">Expand diagram</span>
  </button>
  <details class="doc-diagram-summary">
    <summary>Diagram summary</summary>
    <ul>
      <li><strong>Submilli Agents (hosted by Submilli or BYOC):</strong> Adds Console, Space map, Workspace MCP, channels and triggers, Approvals queue, XChaCha20-Poly1305 vault, and the learning loop (Memory, Skills, Functions, Proposals). Embeds Submilli Runtime in-process.</li>
      <li><strong>Submilli Runtime (open source, Apache-2.0):</strong> Shared foundation providing WebAssembly isolation, Blueprint per-argument permission rules (<code>allow</code>, <code>deny</code>, <code>ask-human</code>, <code>ask-admin</code>), durable execution (the single-node recovery protocol was model-checked in TLA+), typed Packages, and outbound MCP. External frameworks embed Runtime directly (no learning loop). The standalone Runtime server also provides an optional audit file sink.</li>
    </ul>
  </details>
</figure>

Submilli Agents embeds open-source [Submilli Runtime](/docs/runtime/) in the same server binary. Both execute agent-written TypeScript in a WebAssembly sandbox under the same semantic permission evaluator. Choose the product that matches how you run your agents.

| Dimension | Submilli Agents | Submilli Runtime |
| --- | --- | --- |
| Role | Hosted and Enterprise platform for agents with a learning loop | Open-source Apache-2.0 sandbox runtime for agent-written code |
| Best fit when | You want a managed workspace with Console, channels, approvals, and learning | You keep your own agent framework and want WebAssembly sandboxing and Blueprint rules |
| Models and tools | BYO providers (Anthropic, OpenAI, Bedrock, Gemini, xAI, or an OpenAI-compatible endpoint), Packages, outbound MCP | BYO model and harness (Vercel AI SDK, OpenAI Agents SDK, Claude Agent SDK, Mastra, Deep Agents, or custom) |
| Where rules live | On each `Agent` (`spec.permissions`) inside Space grants | In a standalone Blueprint file (`blueprint.yaml`) |
| Channels and control plane | Console chat, Slack, `useChat`, triggers, approvals queue, Workspace MCP | Not included (CLI, Rust crates, HTTP API, inbound `/mcp/<blueprint>`) |
| Learning loop | Memory, Skills, Functions, Learners, Researchers, Proposals | Not included |
| Deployment | Hosted at `agents.submilli.ai` or BYOC in your cloud account | Self-hosted binary, container, or embedded Rust crate |

In Submilli Agents, `spec.permissions` plays the role of the permission rules in a [Submilli Runtime Blueprint](/docs/runtime/reference/permissions/). Both use the same rule language.

Teams keeping an external agent framework can embed [Submilli Runtime](/docs/runtime/) directly, or call a workflow in Submilli Agents over its [HTTP API trigger endpoint](/docs/agents/channels-and-triggers/#call-an-agent-from-your-backend-with-an-api-trigger).

## Start with one workflow

You do not have to move an existing fleet of agents all at once. Start with one recurring or permission-sensitive workflow, such as Pied Piper's daily billing check or refund review, inside a dedicated Space with its own provider keys, outbound MCP servers, and approval rules.

To call that workflow from an existing backend, expose it as an API trigger (`kind: Trigger` with `spec.api`). Your backend passes the trigger's required named string inputs, an `Idempotency-Key` header, and any session secrets the agent binds, then polls run status and pending questions over HTTP.

## What ships and what is planned

| Area | Shipped in v0.1.54 | Planned |
| --- | --- | --- |
| Provisioning | Hosted workspaces provisioned by Submilli, plus BYOC container deployments ([Deploy BYOC](/docs/agents/deploy-byoc/)) | Self-serve workspace signup, Terraform modules and Helm charts |
| Control plane and MCP | [YAML resources](/docs/agents/reference/resources/), immutable revisions, dry runs, Console, CLI, REST API, and [Workspace MCP tools](/docs/agents/reference/workspace-mcp/) | External IdP group claims in role bindings |
| Models and tools | Anthropic, OpenAI, Bedrock, Gemini, xAI, OpenAI-compatible endpoints, GitHub Packages, and outbound Streamable HTTP MCP ([Tools](/docs/agents/tools-and-mcp/)) | Outbound `stdio` MCP, resources, sampling, and elicitation |
| Channels and triggers | Console chat, Slack Socket Mode, `useChat`, cron schedules, Linear and Google Pub/Sub webhooks, and API triggers ([Channels](/docs/agents/channels-and-triggers/)) | `useChat` end-user JWT auth, webhook filters, signed callback delivery, email wait reminders |
| Learning loop | Default-on learning, Git Memory, Skills, Functions, Learners, Researchers, Proposals, and revert ([Learning](/docs/agents/learning/)) | Per-space budgets, semantic Memory search, per-user Memory, remote Git mirror, offline replay |
| Security and durability | Space grants, per-caller rules, XChaCha20-Poly1305 vault, `auth_proxy`, `submilli:human`, SQL transcripts, single-node crash recovery ([Security](/docs/agents/security/)) | Workspace audit view and SIEM sink, KMS key rotation, time-window limits, multi-node clustering, sagas |

## Next steps

- Run your first sandboxed agent in the [Quickstart](/docs/agents/quickstart/).
- Connect Codex, Claude Code, or Cursor in [Workspace MCP](/docs/agents/workspace-mcp/).
- Wire Slack, webhooks, schedules, or API calls in [Channels and triggers](/docs/agents/channels-and-triggers/).
- Read [How agents learn](/docs/agents/learning/) and [Security architecture](/docs/agents/security/) to examine the internals.
- Switch to [Submilli Runtime](/docs/runtime/) if you want the open-source sandbox inside your own agent framework.
