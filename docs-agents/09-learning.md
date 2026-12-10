---
title: "How agents learn"
description: "How Submilli Agents moves repeating work from model calls into Memory, Skills, and admin-reviewed Functions, with trial runs and fallback to the agent's model."
slug: agents/learning
docType: explanation
product: agents
sidebar:
  label: "How agents learn"
  order: 9
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "540b19a82b420cf87215ef76fa18be58abe9650d3fd1b71ff0fbd62939942a87"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

Most production agents start each task from scratch. Even when a morning billing check for Pied Piper follows the same five API calls day after day, a typical agent pays a model to plan the steps, inspect tool schemas, and decide each call again. Paths drift between runs, and bills scale with token volume.

Code mode already cuts model round trips before any learning happens because the agent writes one program to batch multiple API calls in a single turn. On Submilli's 9 Nov 2026 run of the AppWorld benchmark (Stony Brook, ACL 2024, with public results in [submilli/submilli-appworld](https://github.com/submilli/submilli-appworld) measured before learning on open-source Submilli Runtime), Claude Haiku 5.5 on Submilli was 29x cheaper, 2x faster (median 12.9 s against 27.0 s), and had 39% fewer failures than the larger Claude Sonnet 5.5 calling the same tools over MCP.

Submilli Agents puts a learning loop on top of that runtime. Much as a CPU keeps hot data in L1 cache, a workspace keeps proven routines as tested TypeScript code. Once real runs show a pattern that keeps repeating, learners capture facts in `Memory`, write instructions in a `Skill`, and extract stable TypeScript into a `Function` so future triggers run that code directly.

## Three stages from exploration to active code

<img class="doc-diagram doc-diagram-dark" src="/docs/diagrams/agents-learning-loop-dark.svg" alt="Submilli Agents learning loop diagram showing matching trigger runs executing an approved active Function directly as code without calling the agent's model, while new cases, errors, or escalations fall back to the agent's model so a learner can propose a Function for admin review and trial graduation." />
<img class="doc-diagram doc-diagram-light" src="/docs/diagrams/agents-learning-loop-light.svg" alt="Submilli Agents learning loop diagram showing matching trigger runs executing an approved active Function directly as code without calling the agent's model, while new cases, errors, or escalations fall back to the agent's model so a learner can propose a Function for admin review and trial graduation." />

A repeating task shifts across three stages without changing the agent's permission boundaries:

| Stage | What runs | Role of the agent's model | How edge cases run |
| --- | --- | --- | --- |
| Exploration | The agent reads its instructions, inspects APIs, and writes a fresh TypeScript script | Plans the task and writes code | Handled by the agent's model |
| Guided runs | Committed `Memory` notes, `Skill` files, and `trial` `Function` code (newly approved code still verified by the model) | Reads notes and checks `trial` Function output | Model checks each `trial` run before finishing |
| Active Function | Approved `active` `Function` on a schedule, webhook, or API trigger | Skipped when the Function succeeds (separate `submilli:llm` calls inside the code still incur their own cost) | Hands off to the agent's model on error, limit, or `escalate(reason)` |

Open-source [Submilli Runtime](/docs/runtime/) does not ship this learning loop. Teams embedding Submilli Runtime in their own framework get sandboxed code mode and Blueprint rules without Learners, Memory curation, or Function proposals.

## Memory, Skills, and Functions

Lessons from finished runs move through three resources. Observations go into `Memory`, reusable instructions go into a `Skill`, and stable code compiles into a `Function`.

### Memory

A `Memory` is a Space folder of Markdown notes stored in a server-managed Git repository, mounted at `/memory/<name>` and accessed only through the built-in `@submilli/memory` Package (direct `fs.*` and `git.*` access to `/memory/*` is blocked for other callers). The repository contains a learner-curated `overview.md`, frontmatter-indexed notes (`id`, `title`, `description`, `tags`, `sources` pointing to `{ session, sequence }` transcript entries, `status`, and `verified_at`), and an `inbox/` directory for candidate observations.

An agent declares how it may use a Memory under `spec.memories`:

- `read` grants listing, reading, and searching committed notes (`submilli/memory.read`).
- `remember` lets a running program drop candidate observations into `inbox/` (`submilli/memory.remember`).
- `write` lets the Memory's single named `curator` commit notes, update `overview.md`, and drain `inbox/` (`submilli/memory.manage`).

When a session opens, the node injects `overview.md` and a compact `id: description` note index from each readable Memory into the agent's prompt, with separate 4 KiB budgets for overview and index text. Team members can browse, edit, stage retirements, and commit notes under **Learning** -> **Memory** in the Console. The built-in learner instructions tell learners to verify human-authored notes and flag retirements for human review. Because that guidance lives in learner instructions (it is not enforced by a runtime lock or catalog `Proposal`), the server records each Memory change as a Git commit that you can inspect in the Console or undo with **Revert run**.

### Skills

A `Skill` bundles reusable Markdown instructions (`SKILL.md`) and supporting files that agents load on demand via `submilli:skills` (`skill.load`). Workspace admins can grant a commit-pinned or tag-pinned GitHub `SkillRepository` to a Space for team-wide imports, and Space Researchers can propose inline Skills grounded in real transcripts.

### Functions

A `Function` is a compiled TypeScript module stored as a Space resource (`kind: Function`) containing a plain-language `description`, TypeScript `source` with `export function run(...)`, and an `evidence` list citing real `{ session, sequence }` transcript entries the code was lifted from. Parameter and result contracts come straight from the TypeScript signature of `run`.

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

When an `active` Function hits a case it was not written for, it does not fail silently. If the code throws an error, receives invalid arguments, hits a denied Capability or resource budget, or calls `escalate(reason)` from `submilli:functions`, the node increments the Function's `fallbacks` counter and hands the turn to the agent's model. The model receives its regular instructions plus the Function's pinned source, arguments, error, and stack trace so it can finish the work. That fallback session then becomes fresh evidence for the next learner pass.

## Learners and Researchers

Learning is turned on by default (`spec.learning`) for chat and autonomous agents you create. When you create an agent without setting `spec.learning: disabled`, the node aligns a companion Learner agent (`<agent>-learner`, `spec.type: learner`, `spec.subject: { agent: <agent> }`) on a daily UTC trigger. Pausing the learner (`spec.learning: disabled`) disables its triggers while keeping its history and configuration intact.

Two learner roles ship in `v0.1.54`:

- An agent Learner (`subject: { agent: <name> }`) watches one agent. For an autonomous agent, the node provisions a dedicated curated `Memory` (`remember` for the subject, `write` for the Learner). For a chat agent, the Learner proposes Functions and instruction edits and is blocked by runtime policy from writing Memory (`a channel agent's learner may only read memory`). Agent Learners do not create new agents or Skills.
- A Space Researcher (`subject: { space: true }`) watches all agents in a Space against `SpaceProfile.spec.goal`. It must curate at least one Space `Memory` and can propose new agents, shared Skills, cross-agent Functions, promotions, and retirements.

Learners run as normal agents inside your Space, so their own sessions and token spend appear beside the agents they watch. Inside code, a learner imports `@learning` (`facts`, `sessions`, `transcript`, `statistics`, `activate`, `check_function`, `propose`, `list_proposals`). A server-managed read watermark tracks which facts the learner has already processed (completed runs, Console or Slack emoji assessments, Function failures and fallbacks, Memory commits, and denied Proposals) and moves forward only after a pass completes. If a learner run fails, that bookmark stays put so the next pass sees the same facts, and human feedback recorded days later still reaches the learner.

## Admin review, `trial` graduation, and limits

Learners commit Memory updates directly (for autonomous agents and Researchers), while code, agent, Skill, and trigger changes require an admin-approved `Proposal`. Proposals expire after 14 days, cap instruction edits at 20% of the current instruction length or 400 characters (whichever is larger), and reject unreferenced new Functions or Skills. See [Review learned Functions](/docs/agents/review-learned-functions/) for the step-by-step Console and Workspace MCP review workflow, **Track record**, **Side by side**, and **Revert run**.

Approved Functions always start in `trial` (any later source edit resets the Function to `trial` and zeros its revision counters). During `trial`, a bound trigger runs the Function first and passes its result to the agent's model to verify against real inputs. Once clean `trial` runs pass (the built-in learner playbook checks for at least 3 passing runs with zero errors, fallbacks, or negative assessments), the learner may call `activate({ function, revision })` to graduate that exact revision from `trial` to `active` without another approval. Activation fails if the Function changed since it was read, and learners can never activate a `deprecated` Function. Space admins can activate or deprecate any revision directly.

## What ships in v0.1.54 and what is planned

| Area | Shipped in v0.1.54 | Planned |
| --- | --- | --- |
| Memory | Git-backed `Memory` resources, `@submilli/memory`, separate 4 KiB overview and index prompt budgets, Console Memory browser, and Git history with **Revert run** | Semantic search over Memory, per-end-user Memory keyed by chat identity, and remote Git mirroring |
| Functions and triggers | `Function` (`trial`, `active`, `deprecated`, `invalid`), `@functions`, `call_function`, schedule/webhook/API trigger runs without the agent's model, `escalate(reason)` fallback, and transcript **Evidence** links | Shadow mode, canary rollouts, offline transcript replay, and passing a summary of prior external effects to fallback turns |
| Learners and Proposals | Default-on learning (`spec.learning`), Agent Learners and Space Researchers, server-managed read watermarks, durable multi-document Proposals, **Track record**, **Side by side**, measured **Saved so far** views, and **Revert run** | Per-space or per-learner spend budgets (per-run limits still apply) and automatic turn-level model tiering |

To put this loop into practice, walk through approving a Function, checking savings, and rolling back in [Review learned Functions](/docs/agents/review-learned-functions/). For the permission and vault rules that still govern learned Functions, read [Security architecture](/docs/agents/security/) or look up the YAML fields in [Resources](/docs/agents/reference/resources/).
