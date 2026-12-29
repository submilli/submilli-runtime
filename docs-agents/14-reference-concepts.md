---
title: "Concepts and architecture"
description: "Reference concepts for Submilli Agents workspaces, governed Spaces, agents, permissions, sessions, tools, channels, and learning."
slug: "agents/reference/concepts"
docType: reference
product: agents
sidebar:
  label: "Concepts and architecture"
  order: 1
---

A workspace contains Spaces. Each Space brings together agents, people and the resources they can use. The same model can serve two teams while each team keeps its own tools and rules.

## Access and permissions

- **Workspace.** One installation of Submilli Agents. Workspace admins manage shared resources such as models and tools.
- **Space.** A group of agents, settings and sessions for a team or workflow within the workspace.
- **Roles.** What a person or service can do. A role binding assigns a role to a user, group or service account.
- **Grants.** Which resources a Space can use. A grant can make a model available to one team without making it available to another.
- **[Permissions](/docs/agents/permissions-and-approvals/).** Rules that check a tool call and its arguments. A rule can allow the call, block it or require approval.

## Agents and sessions

- **Agent.** Instructions and access to selected tools. For external agents the application supplies the conversation model. Programs run in an isolated sandbox.
- **Model.** The AI model an agent uses to interpret a task, write code or respond. A Space admin can select a model the workspace has granted to that Space.
- **[Tools](/docs/agents/tools-and-mcp/).** Operations the agent can call, such as reading a record or sending a message. Packages, outbound MCP servers and HTTPS access connect agents to other systems.
- **[Channels and triggers](/docs/agents/channels-and-triggers/).** A channel connects a conversation or an external delivery to an agent. A trigger starts a run from a schedule, webhook or API request.
- **[Session](/docs/agents/security/#audit-evidence-and-session-transcripts).** A conversation, autonomous run or external delivery. For chat and autonomous runs, Agents records messages, programs, results and approval decisions. For an External Channel, Agents stores the opening request, executions and controller reports. The application owns the conversation transcript.

## Skills and reusable code

- **[Skill](/docs/agents/learning/#skills).** Instructions in `SKILL.md` and supporting files an agent can load when it needs them. A team can share a procedure across agents.
- **[Learner](/docs/agents/learning/).** A companion agent that reviews finished sessions and proposes improvements for an admin to review.
- **[Function](/docs/agents/learning/#functions).** Code for a repeatable operation. After approval and live trials, a matching trigger or an External Channel client can run the active Function directly. The code can still make permitted model calls.

## Inside a workspace

An installation of Submilli Agents is called a workspace. Submilli's cloud is the default for both free and Enterprise workspaces (under a dedicated path such as `https://agents.submilli.ai/w/pied-piper/`), and Enterprise teams can also deploy a workspace inside their own cloud account (BYOC).

<figure class="doc-diagram-figure">
  <button type="button" class="doc-diagram-trigger" aria-label="Expand diagram of Submilli Agents workspace topology">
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

A [Space](/docs/agents/reference/resources/#space-cluster-user-group-and-clusterrolebinding) groups a team’s agents, their configuration and their sessions. Two teams in one workspace can use different models, tools and access rules. For example, both Billing and Support might use the same model, while only Billing needs a Package that reads invoices.

**Who controls access?**

- **Workspace admins grant resources.** A grant makes a model, Package, outbound MCP server or other shared resource available to a Space. Granting a Package to Billing leaves Support’s grants unchanged.
- **Space admins configure agents.** An admin chooses which granted resources an [Agent](/docs/agents/reference/resources/#agent) uses. [Permission rules](/docs/agents/permissions-and-approvals/) limit operations and argument values separately for the agent’s own code (`main`) and each attached Package. A Space admin cannot expand the workspace grants.
- **Roles control what people and services can do.** For example, someone with only the Approver role can decide a request in **Approvals** without gaining access to full transcripts. A Trigger runner can start API triggers. See [workspace and Space roles](/docs/agents/security/#sign-in-rbac-and-inbound-oauth-21).

**Follow one request through Billing**

1. In the [quickstart](/docs/agents/first-agent/#1-create-a-billing-agent), create `billing-helper` in a Space with a model grant. The agent uses `permissions.default: deny` and allows `http.get` only for `status.pied-piper.example`.
2. Open the agent’s Console chat. This **Channel** connects you to the agent. The conversation creates a **Session**. Ask it to total three charges of $420.00, $185.50, and $94.50 and subtract a $75.00 credit. The code can do that calculation inside the sandbox.
3. Ask it to fetch `https://hooli.example/export`. In chat, select **Inspect session**. Under **What happened**, [check the two program results](/docs/agents/quickstart/#find-the-program-results). Look for `$625.00` on the calculation and `PermissionDeniedError` on the web request.

**Why did the second request fail?** Your role lets you chat with the agent, and the Space has a model grant. Neither gives the program permission to read another host. The runtime checks the host even when the model writes code that tries to reach it.

**What changes as the workflow grows?**

- [Channels and triggers](/docs/agents/channels-and-triggers/) start sessions. Use a Channel for a conversation or external delivery and a Trigger for a schedule, webhook or API call.
- [Packages](/docs/agents/tools-and-mcp/) supply reusable tools. Bind a [Secret](/docs/agents/tools-and-mcp/#wire-sealed-secrets-oauth-and-auth_proxy) by name to keep credentials in the vault. For approved HTTPS calls the auth proxy can add credentials outside the sandbox.
- A Learner can propose a [Function](/docs/agents/review-learned-functions/) from successful sessions. Review the change and check trial results before relying on it for recurring work.
- [Workspace MCP](/docs/agents/workspace-mcp/) lets a coding agent inspect [sessions](/docs/agents/security/#audit-evidence-and-session-transcripts) and preview configuration changes within the access you grant it.

Configuration lives in declarative YAML resources under `agents.submilli.ai/v1`. Applying a change stores an immutable revision. To preview a YAML stream without changing anything, use Console **Review**, Workspace MCP `dry_run_resources`, or `POST /v1/documents?dry_run=true`. Direct YAML stream apply (including `submilli-agents apply`) evaluates documents in order and can persist earlier accepted documents even when a later document is rejected. See the [Resources reference](/docs/agents/reference/resources/) for the list of kinds.

### Console, Space map, and session review

Use the Console to configure agents, watch spend, and inspect runs. With chat access in `system-assistant`, you can describe an agent to **Submilli assistant**, enter keys in masked fields, and review a dry run before applying changes. See [Troubleshoot setup](/docs/agents/quickstart/#troubleshoot-setup) if chat does not open.

From the Space home page you can see recent runs, spend, and open items needing attention (approvals, Proposals, and invalid agents). The Space map plots which channels and triggers feed each agent. Open an agent's **Activity** tab to read transcripts, check revision trends in **Track record**, or line up two sessions in **Side by side**.

### Channels and triggers

Use a `Channel` for conversations or externally controlled jobs and a `Trigger` for autonomous runs.

- Console chat for signed-in staff, supporting file uploads, pasted images, and browser takeover when a browser Package is attached.
- Slack over outbound Socket Mode, supporting mentions, DMs, listen channels (`no_response`), Block Kit approval cards, private modals, and emoji ratings.
- Embedded `useChat` streaming into your own web app over the Vercel AI SDK protocol with backend-issued `sct_` tokens and per-channel `allowed_origins`.
- [External Channels](/docs/agents/embedded-pi/) for applications that own the conversation and invoke learned Functions on typed input.
- Cron schedules, Linear or Google Cloud Pub/Sub webhooks, and HTTP API triggers for fresh autonomous runs.

See [Channels and triggers](/docs/agents/channels-and-triggers/) for setup and verification.

### The learning loop

New user-managed chat, autonomous and external agents start with learning enabled by default, and the server attempts to provision a companion Learner (provisioning can be skipped with a warning if, for example, the Space has no unambiguous default model or a resource name conflicts). Learner agents inspect finished transcripts, errors, and human ratings, commit notes directly to a Git-backed `Memory` for autonomous agents before any Proposal approval, and open `Proposal` diffs for new Functions, prompt edits, trigger bindings or External Channel input bindings. A Space-level Researcher looks across agents in a Space and can propose shared Skills, cross-agent Functions, or new agents.

A Space admin reviews proposed changes to code, agents, Skills, Channels and triggers under **Proposals**. Memory commits are separate. [Revert run](/docs/agents/review-learned-functions/#roll-back-a-function-or-revert-a-learner-run) can undo the latest closed learner run under limited conditions. See [How agents learn](/docs/agents/learning/) for trial runs, activation, and fallback.

### Isolation, permissions, and secrets

Each program an agent writes compiles to WebAssembly inside a sandbox with no raw network socket and no host filesystem access. Ordered per-caller rules on the `Agent` (`main` plus each attached Package) judge Capabilities and argument filters outside the model as `allow`, `deny`, `ask-human`, or `ask-admin`.

Stored secrets and OAuth tokens are sealed with XChaCha20-Poly1305. Code in `main` cannot call `secrets.get` and authenticates outbound HTTPS through server-side `auth_proxy` rules. Attached Packages read declared secrets via `secrets.get` under their own rules. Ephemeral `session` secrets use a per-session data key erased on close. Read [Security architecture](/docs/agents/security/) for the full boundary and durability model.

## Submilli Agents vs. open-source Submilli Runtime

<figure class="doc-diagram-figure">
  <button type="button" class="doc-diagram-trigger" aria-label="Expand diagram of the two products on one execution foundation">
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
| Role | Managed workspace for AI agents on your business systems | Open-source Apache-2.0 sandbox runtime for agent-written code |
| Choose it when | You want a managed workspace with Console, channels, approvals, and learning | You keep your own agent framework and want WebAssembly sandboxing and Blueprint rules |
| Models and tools | BYO providers (Anthropic, OpenAI, Bedrock, Gemini, xAI, or an OpenAI-compatible endpoint), Packages, outbound MCP | BYO model and harness (Vercel AI SDK, OpenAI Agents SDK, Claude Agent SDK, Mastra, Deep Agents, or custom) |
| Where rules live | On each `Agent` (`spec.permissions`) inside Space grants | In a standalone Blueprint file (`blueprint.yaml`) |
| Channels and control plane | Console chat, Slack, `useChat`, External Channels, triggers, approvals queue, Workspace MCP | Not included (CLI, Rust crates, HTTP API, inbound `/mcp/<blueprint>`) |
| Learning loop | Memory, Skills, Functions, Learners, Researchers, Proposals | Not included |
| Deployment | Submilli's cloud by default, or BYOC in your cloud account on the Enterprise plan | Self-hosted binary, container, or embedded Rust crate |
| Durable execution | On by default | Off by default. [Turn it on](/docs/runtime/reference/run-recovery/) |
| Price | Pay as you go, free to try with 100 trillion CPU operations. Enterprise has a $5,000/month minimum, metered by compute, and adds optional BYOC, self-hosted code execution and model-free (deterministic) agents. [See pricing](https://submilli.ai/pricing/) | Free, Apache-2.0 |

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
| Channels and triggers | Console chat, Slack Socket Mode, `useChat`, External Channels, cron schedules, Linear and Google Pub/Sub webhooks, and API triggers ([Channels](/docs/agents/channels-and-triggers/)) | `useChat` end-user JWT auth, webhook filters, signed callback delivery, email wait reminders |
| Learning loop | Default-on learning, Git Memory, Skills, Functions, Learners, Researchers, Proposals, and revert ([Learning](/docs/agents/learning/)) | Per-space budgets, semantic Memory search, per-user Memory, remote Git mirror, offline replay |
| Security and durability | Space grants, per-caller rules, XChaCha20-Poly1305 vault, `auth_proxy`, `submilli:human`, SQL transcripts, single-node crash recovery ([Security](/docs/agents/security/)) | Workspace audit view and SIEM sink, KMS key rotation, time-window limits, multi-node clustering, sagas |
