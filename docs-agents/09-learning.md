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

Most production agents start each task from scratch. Even when a morning billing check for Pied Piper follows the same five API calls day after day, a typical agent pays a model to plan the steps, inspect tool schemas, and decide each call again. Paths drift between runs, and bills scale with token volume.

Code mode already cuts model round trips before any learning happens because the agent writes one program to batch multiple API calls in a single turn. On Submilli's 9 Nov 2026 run of the AppWorld benchmark (Stony Brook, ACL 2024, with public results in [submilli/submilli-appworld](https://github.com/submilli/submilli-appworld) measured before learning on open-source Submilli Runtime), Claude Haiku 5.5 on Submilli was 29× cheaper, 2× faster (median 12.9 s against 27.0 s), and had 39% fewer failures than the larger Claude Sonnet 5.5 calling the same tools over MCP.

Submilli Agents puts a learning loop on top of that runtime. Much as a CPU keeps hot data in L1 cache, a workspace keeps proven routines as tested TypeScript code. Once real runs show a pattern that keeps repeating, learners capture facts in `Memory`, write instructions in a `Skill`, and extract stable TypeScript into a `Function` so future triggers run that code directly.

## Four stages from proposal to active code

<figure class="doc-diagram-figure">
  <button type="button" class="doc-diagram-trigger" aria-label="View Submilli Agents learning loop diagram full size">
    <img class="doc-diagram doc-diagram-dark" src="/docs/diagrams/agents-learning-loop-dark.svg" alt="Submilli Agents learning loop diagram showing matching trigger runs executing an active Function directly as code without calling the agent's model, while new cases, errors, or escalations fall back to the model and progress through four governed stages: 1. Proposal, 2. Admin review, 3. Trial runs, and 4. Active Function." />
    <img class="doc-diagram doc-diagram-light" src="/docs/diagrams/agents-learning-loop-light.svg" alt="Submilli Agents learning loop diagram showing matching trigger runs executing an active Function directly as code without calling the agent's model, while new cases, errors, or escalations fall back to the model and progress through four governed stages: 1. Proposal, 2. Admin review, 3. Trial runs, and 4. Active Function." />
    <span class="doc-diagram-hint" aria-hidden="true">Expand diagram</span>
  </button>
  <details class="doc-diagram-summary">
    <summary>Diagram summary</summary>
    <ul>
      <li><strong>Fast path (4. Active Function):</strong> A schedule, webhook, or API trigger runs a bound <code>active</code> Function directly inside the WebAssembly sandbox without calling the agent's model.</li>
      <li><strong>Fallback path:</strong> New cases, thrown errors, denied Capabilities, or <code>escalate(reason)</code> hand execution back to the agent's model, creating fresh transcript evidence.</li>
      <li><strong>Four governed stages:</strong> (1) <strong>Proposal</strong>: the Learner reviews completed model transcripts, commits Git Memory notes directly for autonomous agents before Proposal approval, and opens a <code>Proposal</code> citing source steps; (2) <strong>Admin review</strong>: a Space admin inspects the diff, permissions, and projected savings and approves or denies; (3) <strong>Trial runs</strong>: the approved Function starts in <code>trial</code> while the agent's model verifies live output (default policy: 3 clean runs); (4) <strong>Active Function</strong>: the verified revision graduates to <code>active</code> and handles matching triggers directly.</li>
      <li><strong>Shared governance:</strong> The same WebAssembly sandbox, permission rules, and transcripts govern every stage.</li>
    </ul>
  </details>
</figure>

Once initial model runs produce a repeating pattern, work moves through four governed stages without changing the agent's permission boundaries:

| Stage | What runs | Role of the agent's model | How edge cases run |
| --- | --- | --- | --- |
| 1. Proposal | Learner inspects finished model transcripts, commits Memory notes (autonomous agents), and opens a `Proposal` with typed `Function` code or edits | Ran the earlier exploratory sessions that supplied evidence | Handled by the agent's model during exploratory runs |
| 2. Admin review | Space admin checks the compiled diff, permission findings, and projected savings, then approves or denies the `Proposal` | No live change applies until approved | Denied notes return to the learner on its next pass |
| 3. Trial runs | Bound trigger runs the newly approved `trial` `Function` first and passes its output to the agent's model to check | Reviews every `trial` run against real inputs before graduation (default learner bar: 3 clean runs) | Model checks and corrects each `trial` run before finishing |
| 4. Active Function | Bound schedule, webhook, or API trigger runs the `active` `Function` directly inside WebAssembly | Skipped when the Function succeeds (separate `submilli:llm` calls inside the code still incur their own cost) | Hands off to the agent's model on error, limit, or `escalate(reason)` |

Open-source [Submilli Runtime](/docs/runtime/) does not ship this learning loop. Teams embedding Submilli Runtime in their own framework get sandboxed code mode and Blueprint rules without Learners, Memory curation, or Function proposals.

## Memory, Skills, and Functions

Lessons from finished runs move through three resources. Observations go into `Memory`, reusable instructions go into a `Skill`, and stable code compiles into a `Function`.

### Memory

A `Memory` is a Space folder of Markdown notes stored in a server-managed Git repository, mounted at `/memory/<name>` and accessed only through the built-in `@submilli/memory` Package (direct `fs.*` and `git.*` access to `/memory/*` is blocked for other callers). The repository contains a learner-curated `overview.md`, frontmatter-indexed notes (`id`, `title`, `description`, `tags`, `sources` pointing to `{ session, sequence }` transcript entries, `status`, and `verified_at`), and an `inbox/` directory for candidate observations.

An agent declares how it may use a Memory under `spec.memories`:

- `read` grants listing, reading, and searching committed notes (`submilli/memory.read`).
- `remember` lets a running program drop candidate observations into `inbox/` (`submilli/memory.remember`).
- `write` lets the Memory's single named `curator` commit notes, update `overview.md`, and drain `inbox/` (`submilli/memory.manage`).

When a session opens, the node injects `overview.md` and a compact `id: description` note index from each readable Memory into the agent's prompt, with separate 4 KiB budgets for overview and index text. Team members can browse, edit, stage retirements, and commit notes under **Learning** -> **Memory** in the Console. The built-in learner instructions tell learners to verify human-authored notes and flag retirements for human review. Because that guidance lives in learner instructions (it is not enforced by a runtime lock or catalog `Proposal`), the server records each Memory change as a Git commit that you can inspect in the Console or undo with **Revert run** (note that reverting a learner run permanently deletes that learner session and its transcript).

### Skills

A `Skill` bundles reusable Markdown instructions (`SKILL.md`) and supporting files that agents load on demand via `submilli:skills` (`skill.load`). Workspace admins can grant a commit-pinned or tag-pinned GitHub `SkillRepository` to a Space for team-wide imports, and Space Researchers can propose inline Skills grounded in real transcripts.

### Functions

A `Function` is a compiled TypeScript module stored as a Space resource (`kind: Function`) containing a plain-language `description`, TypeScript `source` with `export function run(...)`, and an `evidence` list (which can be empty for manually authored Functions, and cites `{ session, sequence }` transcript entries when proposed by a learner). Parameter and result contracts come straight from the TypeScript signature of `run`.

Agents opt in explicitly under `spec.functions` with no wildcards. At admission time, the node compiles the Function against the Space's granted Packages, extracts the Capabilities its source requires, and checks that the invoking agent's permission rules cover them. Because a Function always executes under the invoking agent's rules, lifting code into a Function never widens authority. During a model turn, the agent can call listed Functions via `call_function`, inspect them with `function_source`, or import them from `@functions` using camelCase names (for example `billing-anomaly-scan` imports as `billingAnomalyScan`). A Function's own source cannot import `@functions`.

## Trigger runs without the agent's model and automatic fallback

Chat channels always open on the model because free-form human messages require interpretation, though the model can still call listed Functions during a chat turn. Only a `Trigger` (schedule, webhook, or API trigger) binds a `Function` directly under `spec.run.function`:

```yaml
run:
  agent: billing-daily-check
  prompt: Check Pied Piper billing anomalies and post the summary.
  function: billing-anomaly-scan
```

When the trigger fires, the node opens a session and passes the structured input straight to `run(...)`:

- A schedule trigger passes the tick's zoned ISO timestamp string.
- A webhook trigger passes `{ id, event_type, payload }`.
- An API trigger passes the caller's `{ [inputName]: string }` variables object.

If the Function is `active` and returns cleanly, the run completes without calling the agent's model. If the TypeScript code itself calls `submilli:llm` (for example to classify an unusual note with a small model the agent's rules allow), those bounded calls run under the agent's policy and carry their own model cost.

When an `active` Function hits a case it was not written for, it does not fail silently. If the code throws an error, receives invalid arguments, hits a denied Capability or resource budget, or calls `escalate(reason)` from `submilli:functions`, the node increments the Function's `fallbacks` counter and hands the turn to the agent's model. The model receives its regular instructions plus the Function's pinned source, arguments, and structured failure context (`kind` and `message`, such as `unavailable`, `invalid_arguments`, `escalated`, `permission_denied`, `budget_exhausted`, or `failed`; some fallback reasons provide structured context without a stack trace) so it can finish the work. That fallback session then becomes fresh evidence for the next learner pass.

## Learners and Researchers

Learning is turned on by default (`spec.learning`) for chat and autonomous agents you create. When you create an agent without setting `spec.learning: disabled`, the node attempts to align a companion Learner agent (`<agent>-learner`, `spec.type: learner`, `spec.subject: { agent: <agent> }`) on a daily UTC trigger. Companion Learner provisioning can be skipped with a server warning (`agent learns but has no learner`) if, for example, the Space grants no model or grants multiple models with no installation default, the agent's name cannot be used as a Memory name, that Memory is already curated by another agent or the agent itself, a Learner resource name is taken, or the edit would conflict with the agent's mounts. Pausing a provisioned learner (`spec.learning: disabled`) disables its triggers while keeping its history and configuration intact.

Two learner roles ship in `v0.1.54`:

- An agent Learner (`subject: { agent: <name> }`) watches one agent. For an autonomous agent, the node provisions a dedicated curated `Memory` (`remember` for the subject, `write` for the Learner), and the Learner commits Memory updates directly during its passes without waiting for Proposal approval. For a chat agent, the Learner proposes Functions and instruction edits and is blocked by runtime policy from writing Memory (`a channel agent's learner may only read memory`). Agent Learners do not create new agents or Skills.
- A Space Researcher (`subject: { space: true }`) watches all agents in a Space against `SpaceProfile.spec.goal`. It must curate at least one Space `Memory` and can propose new agents, shared Skills, cross-agent Functions, promotions, and retirements.

Learners run as normal agents inside your Space, so their own sessions and token spend appear beside the agents they watch. Inside code, a learner imports `@learning` (`facts`, `sessions`, `transcript`, `statistics`, `activate`, `check_function`, `propose`, `list_proposals`). A server-managed read watermark tracks which facts the learner has already processed (completed runs, Console or Slack emoji assessments, Function failures and fallbacks, Memory commits, and denied Proposals) and moves forward only after a pass completes. If a learner run fails, that bookmark stays put so the next pass sees the same facts, and human feedback recorded days later still reaches the learner.

## Admin review, `trial` graduation, and limits

Learners commit Memory updates directly (for autonomous agents and Researchers), while code, agent, Skill, and trigger changes require an admin-approved `Proposal`. Proposals expire after 14 days, cap instruction edits at 20% of the current instruction length or 400 characters (whichever is larger), and reject unreferenced new Functions or Skills. See [Review learned Functions](/docs/agents/review-learned-functions/) for the step-by-step Console and Workspace MCP review workflow, **Track record**, **Side by side**, and **Revert run**.

Approved Functions start in `trial`, where a bound trigger runs the Function first and passes its result to the agent's model to verify against real inputs. Under the **default built-in learner policy**, a learner waits for at least 3 clean `trial` runs with zero failures, fallbacks, or negative assessments before calling `activate({ function, revision })` to graduate that exact revision from `trial` to `active` without another approval. Stage transitions follow these server rules:

| Action or edit | Resulting stage | Notes |
| --- | --- | --- |
| New Function or changed `spec.source` | `trial` | Zeros per-revision invocation and fallback counters |
| Changed `description` or `evidence` only (unchanged `source`) | Preserves `trial`, `active`, or `deprecated` | Resets `invalid` to `trial` once the revised document compiles cleanly |
| Edit whose `spec.source` fails to compile | Rejected (no stage change) | Applying a non-compiling edit returns a compile error and leaves the current `trial` or `active` revision unchanged |
| Unchanged operator-managed Function fails recompilation at startup | `invalid` | Recorded as `invalid` during startup declaration reconciliation and refused by both learner and admin activation until revised |
| Learner `activate({ function, revision })` | `trial` -> `active` (keeps `active`) | Fails if revision changed since read; refuses `deprecated` and `invalid` |
| Admin **Activate** (`POST .../activate`) | `trial` or `deprecated` -> `active` (keeps `active`) | Acts on the current revision (`{"revision": "..."}` required; unknown fields rejected); refuses `invalid` |
| Admin **Deprecate** (`POST .../deprecate`) | `trial` or `active` -> `deprecated` (keeps `deprecated`) | Requires `{"revision": "..."}`; refuses `invalid`; remove `spec.run.function` from every bound trigger before deprecating (blocks new invocations while existing open sessions keep their pinned revision until closed) |

When taking a Function off live traffic, pausing a trigger (`spec.disabled: true`) is not enough because a disabled trigger retains its `spec.run.function` binding (while dropping scheduled ticks and webhook matches, rejecting API starts, and still allowing manual schedule **Run now**). Always remove `spec.run.function` from every bound trigger, verify that an enabled unbound trigger completes cleanly through the model, and only then deprecate the Function. Deprecation blocks new trigger and caller invocations while existing open sessions keep their pinned Function revision until closed; close open sessions (`POST /v1/sessions/{id}/close`) if you need immediate cutoff.

## What ships in v0.1.54 and what is planned

| Area | Shipped in v0.1.54 | Planned |
| --- | --- | --- |
| Memory | Git-backed `Memory` resources, `@submilli/memory`, separate 4 KiB overview and index prompt budgets, Console Memory browser, and Git history with **Revert run** | Semantic search over Memory, per-end-user Memory keyed by chat identity, and remote Git mirroring |
| Functions and triggers | `Function` (`trial`, `active`, `deprecated`, `invalid`), `@functions`, `call_function`, schedule/webhook/API trigger runs without the agent's model, `escalate(reason)` fallback, and transcript **Evidence** links | Shadow mode, canary rollouts, offline transcript replay, and passing a summary of prior external effects to fallback turns |
| Learners and Proposals | Default-on learning (`spec.learning`), Agent Learners and Space Researchers, server-managed read watermarks, durable multi-document Proposals, **Track record**, **Side by side**, measured **Saved so far** views, and **Revert run** | Per-space or per-learner spend budgets (per-run limits still apply) and automatic turn-level model tiering |

To put this loop into practice, walk through approving a Function, checking savings, and rolling back in [Review learned Functions](/docs/agents/review-learned-functions/). For the permission and vault rules that still govern learned Functions, read [Security architecture](/docs/agents/security/) or look up the YAML fields in [Resources](/docs/agents/reference/resources/).
