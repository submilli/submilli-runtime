---
title: "How agents learn"
description: "How Submilli Agents moves recurring work from model calls into Git-backed Memory, Skills, and reviewed TypeScript Functions with model-free trigger runs and automatic fallback."
slug: agents/learning
docType: explanation
product: agents
sidebar:
  label: "How agents learn"
  order: 4
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "51a7955e98e18c7361e2c704fa0ac13e02fe9999728a55f15c60699df9b9fcfa"
  confirmedAt: "2026-12-07T13:00:00Z"
---

When an agent handles a recurring business task, most of the token bill goes to rewriting the same orchestration code from scratch. Consider a daily Pied Piper billing-anomaly check. Each morning the model reads its instructions, writes a fresh TypeScript program to pull charges, filter accounts, and post a digest, fixes a compile error or two, and finishes. The judgment step inside that run might cost a fraction of a cent, while asking the model to rediscover the surrounding script costs tens of times more and introduces subtle bugs from one run to the next.

Submilli Agents treats the working TypeScript programs an agent already ran as verifiable evidence. Learning moves stable knowledge into the cheapest store that can still verify it.

On the AppWorld benchmark, moving recurring agent work through this learning loop made runs **29x cheaper**, **2x faster**, and produced **39% fewer failures**.

## Cost progression from dollars to cents to model-free runs

As a recurring workflow stabilizes, its per-run cost moves along a `Dollars -> Cents -> $0 model cost (model-free run)` progression while keeping the same runtime permission boundary:

| Stage | What executes | Typical model cost | What handles edge cases |
| --- | --- | --- | --- |
| Exploration | The agent's model reads instructions, explores APIs, and writes a fresh program each run | Dollars | The agent's model |
| Guided runs | Curated `Memory` notes, `Skill` playbooks, and `trial` `Function` drafts cut rediscovery and retries | Cents | The agent's model reviews `trial` results |
| Active Function | An approved, `active` TypeScript `Function` handles bound trigger runs directly | `$0` model cost (model-free run) | Automatic fallback to the agent's model on error or `escalate(reason)` |

| Store | What it holds | How it is verified | Who consumes it |
| --- | --- | --- | --- |
| Memory (`kind: Memory`) | Facts about tools, team preferences, quirks, and prior outcomes | Checking against session transcripts | Agent programs at runtime, and the model via session prompt indexes |
| Playbooks (`kind: Skill`, instructions) | Written guidance where judgment is still needed | Evidence links and human approval | The model |
| Code (`kind: Function`) | Reviewed TypeScript programs stored as space resources | Execution in real sessions | The runtime, with or without the agent's model |

Prose in model instructions is the most expensive store, curated facts in Memory are cheaper, and compiled TypeScript Functions are the cheapest and most deterministic. When evidence later turns against a Function or note, the learning loop pulls that behavior back up for review.

## From Memory to Skills to Functions

Knowledge moves down three declarative primitives before a trigger stops calling the agent's model.

### Memory

A `Memory` is a named, space-owned collection of Markdown notes backed by a server-managed Git repository and accessed through the built-in `@submilli/memory` Package mounted at `/memory/<name>`. Each Memory holds a learner-maintained `overview.md`, frontmatter-indexed notes (carrying `id`, `title`, `description`, `tags`, `sources` pointing to `{session, sequence}`, `status`, and `verified_at`), and an `inbox/` directory for candidate observations.

Nothing creates a Memory implicitly. A space admin defines the `Memory` resource with its instructions and an optional single `curator` agent, and each agent declares the memories it uses under `spec.memories` with one of three access levels:

- `read` lists, reads, and lexically searches committed notes (`memory.read`).
- `remember` adds `new Memory(name).remember(text)` to drop candidate observations into `inbox/` (`memory.remember`).
- `write` publishes notes, updates `overview.md`, and drains `inbox/` (`memory.manage`), admitted only for the Memory's named `curator`.

When a session opens, the node injects the committed overview and a compact `id: description` index from each readable Memory into the session prompt, with separate 4 KiB budgets for overview and index text. People can also browse, edit, and commit notes directly through the Console's **Memory** page. A learner verifies human notes like its own and never retires a human note without proposing the change.

### Skills

A `Skill` holds reusable instructions and files that agents load while writing programs. Workspace admins can grant a GitHub `SkillRepository` to a space so teams import maintained Skills into their space, and space-level Researcher learners can propose shared Skills backed by session transcripts.

### Functions

A `Function` is a compiled TypeScript program stored as a space resource under `agents.submilli.ai/v1`. It declares a description, JSON schemas for `parameters` and `result`, source code (`export function run(params)`), and an `evidence` list naming the real sessions and transcript sequence entries it was lifted from.

Agents list the Functions they use explicitly under `spec.functions` with no wildcards. Admission checks that the agent's own permission rules cover the Capabilities derived from the Function's source. Because a Function executes under the invoking agent's permissions, crystallizing code into a Function never widens authority. Model turns can call listed Functions directly through `call_function`, inspect them with `function_source`, or import them from `@functions`.

### Model-free trigger runs with automatic model fallback

Only a `Trigger` (schedule, webhook, or API trigger) can bind a `Function` directly alongside `prompt`. Chat channels always start with the model because interpreting open-ended user messages is the model's job, though the model can still call the agent's Functions during a chat turn.

```yaml
run:
  agent: billing-daily-check
  prompt: Check Pied Piper billing anomalies and post the summary.
  function: billing-anomaly-scan
```

When a bound trigger fires, the node opens a normal session and passes the trigger input directly to the Function. A schedule passes a zoned ISO timestamp string, a webhook passes a normalized `{ id, event_type, payload }` object, and an API trigger passes the caller's `api.inputs` object.

When the Function is `active` and succeeds, the session completes with no call to the agent's model. Inside its code, the Function can still call `submilli:llm` against a smaller model allowed by the agent's rules for bounded judgment. If the Function throws an error, returns output that fails its result schema, receives invalid arguments, hits a denied Capability or execution budget, or calls `escalate(reason)`, the node hands the turn to the agent's model automatically. The model receives its regular instructions along with the Function's pinned source, the arguments, and the error, then finishes the run. That recovery run becomes evidence for the learner's next revision.

## How Dreamers and Researchers observe sessions

Learners are ordinary `Agent` resources with `spec.type: learner` and an immutable `spec.subject`. They run on standard triggers (created from shipped defaults on an agent's **Learning** tab or the space's **Learners** page, and editable afterwards), so a learner's own sessions and costs appear alongside the agents it studies.

Each learner uses the `@learning` library (`facts`, `sessions`, `transcript`, `statistics`, `propose`, and `list_proposals`) scoped to its subject. The node advances a cursor over new facts instead of tracking only closed sessions, so late outcomes such as human feedback arriving days later still reach the learner. Facts cover closed sessions with status and cost, Console and Slack emoji assessments, Function failures, fallbacks, Memory commits, and proposal denials. A failed learner pass does not advance the cursor, so no fact is skipped.

Two learner subjects ship in v0.1.50.

- A Dreamer (`subject: { agent: <name> }`) studies one agent. It reads that agent's transcripts, state, assessments, and Function statistics, curates its Memory directly, and opens Proposals for new Functions, shorter instructions, additions to `spec.functions`, and trigger bindings. A Dreamer never creates agents and never writes Skills.
- A Researcher (`subject: { space: true }`) studies all agents in a space against the space's goal (`SpaceProfile`). It curates space-wide Memory directly and opens Proposals for new agents, shared Skills, cross-agent Functions, promotions from agent scope to space scope, and retirements.

Only Memory updates are committed directly by a learner. All changes to Functions, agents, triggers, and Skills go through Proposals.

## Reviewing Proposals and measuring savings in the Console

A `Proposal` bundles related documents in dependency order, for example a new `Function`, the edit adding it to an `Agent`, and the `Trigger` update binding it. Nothing changes until a space admin approves it.

### Before approval

Open **Learners** in your space (or an agent's **Learning** tab) and select **Review** on a pending Proposal. The Console automatically checks whether any target resource revision moved on (marking stale proposals `Outdated` and withholding **Approve**) and runs a live dry run against current state.

When a pending Proposal hands a trigger to a Function, the header band displays two figures under **What it can save**.

- The **Cost per run** figure (`Measured` beside `estimate`) compares the measured average cost of recent trigger runs against an estimate of what the program itself spent without the orchestrating model.
- The **Saves about** figure (`Estimate` per month) projects monthly savings from trigger cadence and cited runs. Real savings start once the Function becomes `active`.

Under **Changes**, each folded row expands to show syntax-highlighted TypeScript for a new Function or a line-by-line **YAML diff** for an edited resource. At the foot of the page, **The learner's reasoning** shows the rationale alongside an **Open the learner session** link to the exact learner transcript. If you choose **Deny**, the Console asks for a written reason that the learner reads on its next pass.

### Durable acceptance

Selecting **Approve** starts a durable acceptance job that applies documents one by one in dependency order using conditional revision writes. While Packages compile or documents apply, the Proposal stays visible in the queue marked `Applying`. If a step is refused, the job parks on that step with the reason instead of failing silently, and restarts resume applying jobs from their last recorded step.

### After approval

Once the approved Function runs on real triggers, the Proposal page and the Function overview page replace projections with observed measurements.

- On an accepted Proposal, the header switches to **Saved so far** (an estimate comparing runs finished without fallback against the pre-Function model average) and **Cost per run now** (`Measured`, or **Cost per run on trial** while still on trial).
- On the Function overview page, **Saved so far** shows estimated savings and measured active and trial cost per run, **Use** tracks `Invocations`, `Failures`, and `Fallbacks`, and **Evidence** lists each source session and sequence number as a clickable row opening that transcript directly at `#seq-N`.

## The `trial` and `active` lifecycle

Functions do not jump straight to unattended execution.

1. A newly proposed Function starts in `trial`. Any edit to a Function's source creates a new revision starting back in `trial` with its revision statistics reset to zero.
2. While on `trial`, a bound trigger executes the Function first, then calls the agent's model to review the result and produce the final completion. Because the model checks an output instead of writing a program from scratch, trial verification stays grounded in real traffic.
3. Once a revision accumulates a clean trial record (the shipped learner playbook requires at least 3 successful trial runs with no failures, fallbacks, or failed assessments), a learner can activate that exact revision (`activate({ function, revision })`). Activation is refused if the Function has changed since the revision read, and a learner never activates a `deprecated` Function. Space admins can also activate or deprecate a Function directly at any time.
4. Once `active`, successful trigger runs finish with no call to the agent's model. Failures or `escalate(reason)` calls fall back to the agent's model automatically and increment `fallbacks`.

## Reverting the latest learner run

If a learner pass wrote noisy Memory notes or opened unhelpful Proposals, a space admin can undo it from **Recent runs** on the learner's Agent page by selecting **Revert run** (`POST /v1/sessions/{id}/revert-learner-run`).

The server allows an automatic revert only when four conditions hold:

- The session is the learner's latest closed run and no learner run is open.
- None of the run's Proposals have been approved.
- The learner curates at most one Memory (learners that write to multiple memories are ineligible for automatic revert).
- No conflicting Memory edits landed after that run, and the run's Memory changes can be attributed cleanly.

Reverting appends a reversal commit to the curated Memory (preserving both the original commit and its reversal in Git history), restores archived inbox candidates, deletes the learner session and its unapproved Proposals, and resets the learner's fact cursor to zero. Candidates submitted to other memories stay outside the revert.

## What ships in v0.1.50 and what is planned

| Capability | Shipped in v0.1.50 | Not shipped in v0.1.50 |
| --- | --- | --- |
| Memory | Git-backed `Memory` resources, `@submilli/memory`, 4 KiB prompt overview and index injection, Console Memory browser, and human-note protection | Semantic search or embeddings over Memory, per-end-user Memory keyed by chat identity (use KV or Volumes instead), and remote Git mirroring |
| Functions and triggers | `Function` resources (`trial`, `active`, `deprecated`), `@functions`, `call_function`, model-free schedule, webhook, and API trigger runs, automatic model fallback, and `#seq-N` Evidence links | Shadow mode, canary rollouts, offline re-execution of past transcripts, and passing a summary of prior external effects to fallback turns |
| Learners and Proposals | Dreamer and Researcher `learner` agents, node-managed fact cursors, multi-document Proposals with durable acceptance, pre-approval and post-approval cost views, and latest-run revert | Per-space or per-learner spend budgets (per-run token limits still apply) and turn-level automatic model tiering (use `submilli:llm` inside code instead) |

## Next steps

- Review how permissions, credentials, uploads, and approvals govern both agents and Functions in [Security, permissions, and approvals](/docs/agents/security/).
- Connect a coding agent to inspect Functions, Memory, and transcripts from your IDE in [Connect Claude Code, Cursor, or Codex over Workspace MCP](/docs/agents/workspace-mcp/).
- Run your first governed agent in the [Quickstart](/docs/agents/quickstart/).
