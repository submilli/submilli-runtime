---
title: "How agents learn"
description: "How Submilli Agents moves repeating work from model calls into Memory, Skills, and admin-reviewed Functions, with trial runs and fallback to the agent's model."
slug: agents/learning
docType: explanation
product: agents
sidebar:
  label: "How agents learn"
  order: 9
---

Suppose Pied Piper checks invoices every morning. If each check needs the same five API calls, the agent can save time and model calls by reusing the code that worked yesterday.

Submilli Agents adds a learning loop. For autonomous agents, learners can write facts directly to `Memory`. They can also propose reusable TypeScript Functions. A Space Researcher can propose shared Skills. A Space admin reviews these proposed changes before they take effect.

## Four stages from proposal to active code

<figure class="doc-diagram-figure">
  <button type="button" class="doc-diagram-trigger" aria-label="Expand diagram of Submilli Agents learning loop">
    <img class="doc-diagram doc-diagram-dark" src="/docs/diagrams/agents-learning-loop-dark.svg" alt="A proposed Function goes through admin review and trial runs. Once active, it runs matching triggers as code. Errors, resource limits, denied calls or explicit escalation can return control to the model." />
    <img class="doc-diagram doc-diagram-light" src="/docs/diagrams/agents-learning-loop-light.svg" alt="A proposed Function goes through admin review and trial runs. Once active, it runs matching triggers as code. Errors, resource limits, denied calls or explicit escalation can return control to the model." />
    <span class="doc-diagram-hint" aria-hidden="true">Expand diagram</span>
  </button>
  <details class="doc-diagram-summary">
    <summary>Diagram summary</summary>
    <ul>
      <li><strong>Fast path (4. Active Function):</strong> A schedule, webhook, or API trigger runs a bound <code>active</code> Function directly inside the WebAssembly sandbox. The code can still make permitted model calls.</li>
      <li><strong>Fallback path:</strong> Thrown errors, resource limits, denied Capabilities, or <code>escalate(reason)</code> hand execution back to the agent's model, creating fresh transcript evidence.</li>
      <li><strong>Four stages:</strong> A learner proposes a change based on completed runs. A Space admin inspects the diff and approves or denies it. The agent's model checks live trial outputs. Once active, the Function handles matching triggers directly.</li>
      <li><strong>Shared governance:</strong> The same WebAssembly sandbox, permission rules, and transcripts govern every stage.</li>
    </ul>
  </details>
</figure>

Once initial model runs produce a repeating pattern, work moves through four governed stages without changing the agent's permission boundaries:

| Stage | What happens | Who checks it |
| --- | --- | --- |
| 1. Proposal | A Learner reviews finished runs and opens a `Proposal` with a new `Function` or an edit | The server compiles any code in it |
| 2. Admin review | A Space admin reads the changes, the dry run result and the projected savings, then approves or denies the Proposal | The Space admin. The dry run checks that the agent's rules cover what the code needs |
| 3. Trial runs | A trigger runs the new Function first, on real inputs | The agent's model checks and corrects each result |
| 4. Active Function | A schedule, webhook or API trigger runs the Function directly | No model review. The session record shows each run |

- Learned code does not run on live work until an admin approves it. If an admin denies a Proposal, the reason goes back to the Learner for its next pass.
- An active Function skips the agent's model when it succeeds. Any `submilli:llm` calls inside the code keep their own cost.
- An error, a limit or `escalate(reason)` hands the run back to the agent's model.

Open-source [Submilli Runtime](/docs/runtime/) does not ship this learning loop. Teams embedding Submilli Runtime in their own framework get sandboxed code mode and Blueprint rules without Learners, Memory curation, or Function proposals.

## Savings before learning

Before learning, an agent can already reduce model calls by batching API requests in one program. AppWorld is a public benchmark for AI agents (Stony Brook, ACL 2024). On 9 November 2026, Submilli ran [AppWorld](https://github.com/submilli/submilli-appworld) on open-source Submilli Runtime, running each model once. Claude Sonnet 5.5 calling tools over MCP cost about 29 times as much as Claude Haiku 5.5 on Runtime. Haiku ran about 2 times as fast. Median run time fell from 27.0 to 12.9 seconds, with 39% fewer failures. These results compare two model and tool configurations before learning.

## Memory, Skills, and Functions

Lessons from finished runs move through three resources. Observations go into `Memory`, reusable instructions go into a `Skill`, and stable code compiles into a `Function`.

### Memory

A `Memory` is a Space folder of Markdown notes stored in a server-managed Git repository, mounted at `/memory/<name>` and accessed only through the built-in `@submilli/memory` Package (direct `fs.*` and `git.*` access to `/memory/*` is blocked for other callers). The repository contains a learner-curated `overview.md`, frontmatter-indexed notes (`id`, `title`, `description`, `tags`, `sources` pointing to `{ session, sequence }` transcript entries, `status`, and `verified_at`), and an `inbox/` directory for candidate observations.

An agent declares how it may use a Memory under `spec.memories`:

- `read` grants listing, reading, and searching committed notes (`submilli/memory.read`).
- `remember` lets a running program drop candidate observations into `inbox/` (`submilli/memory.remember`).
- `write` lets the Memory's single named `curator` commit notes, update `overview.md`, and drain `inbox/` (`submilli/memory.manage`).

When a session opens, the server injects `overview.md` and a compact `id: description` note index from each readable Memory into the agent's prompt, with separate 4 KiB budgets for overview and index text. Team members can browse, edit, stage retirements, and commit notes under **Learning** → **Memory** in the Console. The built-in learner instructions tell learners to verify human-authored notes and flag retirements for human review. The server tracks changes in Git. [Revert run](/docs/agents/review-learned-functions/#undo-a-learner-run) permanently deletes the learner session and transcript. Only the latest closed run is eligible, and only if none of its Proposals have been approved. Other limits apply.

### Skills

A `Skill` bundles reusable Markdown instructions (`SKILL.md`) and supporting files that agents load on demand via `submilli:skills` (`skill.load`). Workspace admins can grant a commit-pinned or tag-pinned GitHub `SkillRepository` to a Space for team-wide imports, and Space Researchers can propose inline Skills grounded in real transcripts.

### Functions

A `Function` is a compiled TypeScript module stored as a Space resource (`kind: Function`) containing a plain-language `description`, TypeScript `source` with `export function run(...)`, and an `evidence` list (which can be empty for manually authored Functions, and cites `{ session, sequence }` transcript entries when proposed by a learner). Parameter and result contracts come straight from the TypeScript signature of `run`.

Agents opt in explicitly under `spec.functions` with no wildcards. At admission time, the server compiles the Function against the Space's granted Packages, extracts the Capabilities its source requires, and checks that the invoking agent's permission rules cover them. Because a Function always executes under the invoking agent's rules, lifting code into a Function never widens authority. During a model turn, the agent can call listed Functions via `call_function`, inspect them with `function_source`, or import them from `@functions` using camelCase names (for example a Function named `check-invoices` imports as `checkInvoices`). A Function's own source cannot import `@functions`.

<span id="trigger-runs-without-the-agents-model-and-automatic-fallback"></span>

## How triggers run Functions and fall back to the model

Chat channels always open on the model because free-form human messages require interpretation, though the model can still call listed Functions during a chat turn. An [External Channel](/docs/agents/embedded-pi/) can bind a Function to a named input. Pi invokes a compatible entry and reviews trials with the customer’s model. A denial or exhausted budget stops that path.

A `Trigger` (schedule, webhook, or API trigger) binds a Function under `spec.run.function`.

```yaml
run:
  agent: billing-daily-check
  prompt: Check Pied Piper billing anomalies and post the summary.
  function: billing-anomaly-scan
```

When the trigger fires, the server opens a session and passes the structured input straight to `run(...)`:

- A schedule trigger passes the tick's zoned ISO timestamp string.
- A webhook trigger passes `{ id, event_type, payload }`.
- An API trigger passes the caller's `{ [inputName]: string }` variables object.

When an `active` Function returns normally, the agent’s model skips the trial-stage review. If the TypeScript code itself calls `submilli:llm` (for example to classify an unusual note with a small model the agent's rules allow), those bounded calls run under the agent's permission rules and carry their own model cost.

### Decide who handles an exception

Suppose a carrier renames the tracking field in its shipment updates. You can handle that change in two ways.

- **Model free.** A person handles the exception. Check for the expected field in the Function. If it’s missing, return a result such as `{ status: "needs_review", reason: "missing tracking_id" }` and have your application route it to a person. The Function completes normally. If the code makes no call to the agent's model, this path uses no model.
- **Code first.** The agent’s model handles the exception. Call `escalate(reason)` to let the model try to recover the tracking number under the same permissions. A Learner can use a successful recovery to propose a code change. An admin reviews the change before it enters trials.

The `escalate(reason)` helper hands work to the **model**. To escalate to a person without a call to the agent's model, handle the case explicitly and return normally.

### What triggers automatic fallback?

If the code throws an error, receives invalid arguments, hits a denied Capability or resource budget, or calls `escalate(reason)` from `submilli:functions`, the server increments the Function's `fallbacks` counter and hands the turn to the agent's model. The model receives its regular instructions plus the Function's pinned source, arguments, and structured failure context (`kind` and `message`, such as `unavailable`, `invalid_arguments`, `escalated`, `permission_denied`, `budget_exhausted`, or `failed`) so it can finish the work. That fallback session then becomes fresh evidence for the next learner pass.

## Learners and Researchers

Learning is turned on by default (`spec.learning`) for chat, autonomous and external agents you create. When you create an agent without setting `spec.learning: disabled`, the server attempts to align a companion Learner agent (`<agent>-learner`, `spec.type: learner`, `spec.subject: { agent: <agent> }`) on a daily UTC trigger. Companion Learner provisioning can be skipped with a server warning (`agent learns but has no learner`) if, for example, the Space grants no model or grants multiple models with no installation default, the agent's name cannot be used as a Memory name, that Memory is already curated by another agent or the agent itself, a Learner resource name is taken, or the edit would conflict with the agent's mounts. Setting `spec.learning: disabled` on the subject agent pauses its learner's triggers while keeping its history and configuration intact.

The server supports two learner roles.

- An agent Learner (`subject: { agent: <name> }`) watches one agent. For an autonomous agent, the server provisions a dedicated curated `Memory` (`remember` for the subject, `write` for the Learner), and the Learner commits Memory updates directly during its passes without waiting for Proposal approval. For a chat agent, the Learner proposes Functions and instruction edits and cannot write Memory (`a channel agent's learner may only read memory`). An external agent’s Learner has read-only Memory access and can propose a trial Function bound to a Channel input. Agent Learners do not create new agents or Skills.
- A Space Researcher (`subject: { space: true }`) watches all agents in a Space against `SpaceProfile.spec.goal`. It must curate at least one Space `Memory` and can propose new agents, shared Skills, cross-agent Functions, promotions, and retirements.

Learners run as normal agents inside your Space, so their own sessions and token spend appear beside the agents they watch. Inside code, a learner imports `@learning` (`facts`, `external_evidence`, `sessions`, `transcript`, `statistics`, `activate`, `check_function`, `propose`, `list_proposals`). A server-managed read watermark tracks which facts the learner has already processed (completed runs, Console or Slack emoji assessments, Function failures and fallbacks, Memory commits, and denied Proposals) and moves forward only after a pass completes. If a learner run fails, that bookmark stays put so the next pass sees the same facts, and human feedback recorded days later still reaches the learner.

## Admin review, `trial` graduation, and limits

Learners commit Memory updates directly (for autonomous agents and Researchers), while code, agent, Skill, Channel and trigger changes require an admin-approved `Proposal`. Proposals expire after 14 days, cap instruction edits at 20% of the current instruction length or 400 characters (whichever is larger), and reject unreferenced new Functions or Skills. See [Review learned Functions](/docs/agents/review-learned-functions/) for the step-by-step Console and Workspace MCP review workflow, **Track record**, **Side by side**, and **Revert run**.

A bound trigger runs the approved Function on real inputs during `trial`. The agent's model checks the result. The default learner instructions require at least three successful trials of the same revision, no failures or fallbacks, no human assessment of failure, and no unresolved review problems. The learner can then call `activate({ function, revision })` without another approval. The server checks the revision and stage but does not enforce the trial threshold.

| Action or edit | Resulting stage | Notes |
| --- | --- | --- |
| New Function or changed `spec.source` or required tool contracts | `trial` | Zeros per-revision invocation and fallback counters |
| Changed `description` or `evidence` only (unchanged `source`) | Preserves `trial`, `active`, or `deprecated` | Resets `invalid` to `trial` once the revised document compiles cleanly |
| Edit whose `spec.source` fails to compile | Rejected (no stage change) | Applying a non-compiling edit returns a compile error and leaves the current `trial` or `active` revision unchanged |
| Unchanged operator-managed Function fails recompilation at startup | `invalid` | Recorded as `invalid` during startup declaration reconciliation and refused by both learner and admin activation until revised |
| Learner `activate({ function, revision })` | `trial` -> `active` (keeps `active`) | Fails if revision changed since read. Refuses `deprecated` and `invalid` |
| Admin **Activate** (`POST .../activate`) | `trial` or `deprecated` -> `active` (keeps `active`) | Acts on the current revision (`{"revision": "..."}` required, unknown fields rejected). Refuses `invalid` |
| Admin **Deprecate** (`POST .../deprecate`) | `trial` or `active` -> `deprecated` (keeps `deprecated`) | Requires `{"revision": "..."}`. Refuses `invalid`. Remove `spec.run.function` from every bound trigger before deprecating (blocks new invocations while existing open sessions keep their pinned revision until closed) |

To [take a Function off live traffic](/docs/agents/review-learned-functions/#remove-a-function-from-live-traffic), unbind its triggers and Channel inputs first. Pausing a trigger keeps its binding.

## What ships and what is planned

| Area | Shipped | Planned |
| --- | --- | --- |
| Memory | Git-backed `Memory` resources, `@submilli/memory`, separate 4 KiB overview and index prompt budgets, Console Memory browser, and Git history with **Revert run** | Semantic search over Memory, per-end-user Memory keyed by chat identity, and remote Git mirroring |
| Functions and triggers | `Function` (`trial`, `active`, `deprecated`, `invalid`), `@functions`, `call_function`, direct Function execution on schedule, webhook and API triggers, `escalate(reason)` fallback, and transcript **Evidence** links | Shadow mode, canary rollouts, offline transcript replay, and passing a summary of prior external effects to fallback turns |
| Learners and Proposals | Default-on learning (`spec.learning`), Agent Learners and Space Researchers, server-managed read watermarks, durable multi-document Proposals, **Track record**, **Side by side**, measured **Saved so far** views, and **Revert run** | Per-space or per-learner spend budgets (per-run limits still apply) and automatic turn-level model tiering |

To put this loop into practice, walk through approving a Function, checking savings, and rolling back in [Review learned Functions](/docs/agents/review-learned-functions/). For the permission and vault rules that still govern learned Functions, read [Security architecture](/docs/agents/security/) or look up the YAML fields in [Resources](/docs/agents/reference/resources/).
