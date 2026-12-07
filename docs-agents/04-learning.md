---
title: "How agents learn"
description: "How Submilli Agents uses completed runs to curate Memory and propose Skills and Functions, with admin review, trial runs, and fallback to the agent's model."
slug: agents/learning
docType: explanation
product: agents
sidebar:
  label: "How agents learn"
  order: 4
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "9d7966e7ceb457dc4b3eb7de6583baa8c795b7d924c540862226cbed8acc882b"
  confirmedAt: "2026-12-07T15:00:00Z"
---

For each task, an agent in Submilli writes a TypeScript program that calls its granted tools. When the same workflow runs every morning, such as a Pied Piper billing check, the agent repeats nearly identical steps on each run. Once a program works in completed runs, a learner agent can lift that working code into a reusable `Function` for an admin to approve. Matching trigger runs can then execute the approved Function directly instead of asking the agent's model to write the script again.

Before any learning runs, code mode on the open-source runtime already cuts model round trips compared with tool calling. On Submilli's 9 Nov 2026 AppWorld run (`submilli/submilli-appworld`), Claude Haiku 5.5 on Submilli was 29x cheaper, 2x faster (median 12.9 s against 27.0 s), and had 39% fewer failures than Claude Sonnet 5.5 calling the same tools over MCP. Submilli Agents builds the learning loop on top of that runtime.

## How recurring work moves into Functions

A repeating workflow moves across three stages without leaving the agent's permission rules:

| Stage | What runs | Agent's model | Edge cases |
| --- | --- | --- | --- |
| Exploration | The agent reads instructions, inspects APIs, and writes a fresh program | Writes the code | Handled by the agent's model |
| Guided runs | `Memory` notes, `Skill` playbooks, and `trial` `Function` drafts | Uses notes and reviews `trial` output | Model checks each `trial` run |
| Active Function | Approved `active` `Function` bound to a trigger | Skipped when the Function succeeds (separate model calls inside the code still carry their own cost) | Falls back to the agent's model on error or `escalate(reason)` |

## Memory, Skills, and Functions

Learners save facts in `Memory`, written guidance in `Skill` resources, and working TypeScript in `Function` resources. When later runs contradict an earlier note or Function, learners read those failures and can propose edits or retirements.

### Memory

A `Memory` is a space-owned folder of Markdown notes stored in a server-managed Git repository and mounted at `/memory/<name>` through the `@submilli/memory` Package. It holds a learner-maintained `overview.md`, frontmatter-indexed notes (`id`, `title`, `description`, `tags`, `sources` pointing to `{session, sequence}`, `status`, and `verified_at`), and an `inbox/` directory for candidate observations.

A space admin creates each `Memory` explicitly with instructions and an optional single `curator` agent. Agents then opt in under `spec.memories`:

- `read` lists, reads, and searches committed notes (`memory.read`).
- `remember` exposes `new Memory(name).remember(text)` so a running program can leave candidate notes in `inbox/` (`memory.remember`).
- `write` commits notes, updates `overview.md`, and drains `inbox/` (`memory.manage`), allowed only for the Memory's named `curator`.

When a session opens, the node places the committed overview and a compact `id: description` index from each readable Memory into the session prompt, with separate 4 KiB budgets for overview and index text. Teammates can also browse, edit, and commit notes from the Console **Memory** page. Learners check human-authored notes the same way they check their own, and they never retire a human note without opening a Proposal.

### Skills

A `Skill` packages reusable instructions and supporting files that agents read while writing code. Workspace admins can grant a GitHub `SkillRepository` to a space so teams import shared Skills, and space-level Researcher learners can propose Skills grounded in session transcripts.

### Functions

A `Function` is a TypeScript program stored as a space resource under `agents.submilli.ai/v1`. It defines a description, JSON schemas for `parameters` and `result`, source code (`export function run(params)`), and an `evidence` list referencing the real sessions and sequence numbers the code was lifted from.

Agents list the Functions they may call under `spec.functions` with no wildcards. Admission checks that the agent's permission rules cover the Capabilities derived from the Function's source. Because a Function always runs under the invoking agent's permissions, reusing code as a Function never widens access. During a model turn, the model can invoke listed Functions with `call_function`, read their source with `function_source`, or import them from `@functions`.

### Functions in trigger runs and model fallback

Only a `Trigger` (schedule, webhook, or API trigger) binds a `Function` directly alongside `prompt`. Chat channels always start with the model because open-ended user messages need interpretation, though the model can still call the agent's Functions during a chat turn.

```yaml
run:
  agent: billing-daily-check
  prompt: Check Pied Piper billing anomalies and post the summary.
  function: billing-anomaly-scan
```

When a bound trigger fires, the node opens a session and sends the trigger payload straight to the Function: a zoned ISO timestamp string for a schedule, a normalized `{ id, event_type, payload }` object for a webhook, or the caller's `api.inputs` object for an API trigger.

If the Function is `active` and finishes cleanly, the run completes without calling the agent's model. Inside its own TypeScript code, the Function may still call `submilli:llm` when the agent's rules allow it, and those calls carry their own model costs. When the Function throws an error, returns output that fails its result schema, receives invalid arguments, hits a denied Capability or resource limit, or calls `escalate(reason)`, the node hands the turn to the agent's model. The model receives its regular instructions plus the Function's pinned source, arguments, and error so it can continue the run, and that fallback run becomes new evidence for the next learner pass.

## How Dreamers and Researchers observe sessions

Learners are normal `Agent` definitions with `spec.type: learner` and a fixed `spec.subject`. They run on standard triggers (created from defaults under an agent's **Learning** tab or the space **Learners** page), so their own runs and spend appear right next to the agents they watch.

Inside code, a learner calls `@learning` (`facts`, `sessions`, `transcript`, `statistics`, `propose`, and `list_proposals`). Rather than scanning only closed sessions, the node moves a cursor forward over new facts: completed runs with cost, Console or Slack emoji ratings, Function failures and fallbacks, Memory commits, and denied proposals. That way human feedback arriving days later still gets picked up. If a learner pass fails, the cursor stays where it was so the next run sees the same facts.

Two learner subjects ship in v0.1.50:

- A Dreamer (`subject: { agent: <name> }`) follows one agent. It reads that agent's transcripts, state, assessments, and Function metrics, commits updates to its Memory, and proposes new Functions, shorter instructions, additions to `spec.functions`, and trigger bindings. A Dreamer does not create agents or write Skills.
- A Researcher (`subject: { space: true }`) follows all agents in a space against the `SpaceProfile` goal. It curates space-wide Memory and proposes new agents, shared Skills, cross-agent Functions, promotions from one agent to the space, and retirements.

Learners write Memory updates directly and propose Function code, agent, trigger, and Skill changes for admin review. After an approved Function completes clean trial runs, a learner can activate that exact revision without another approval.

## Reviewing Proposals and checking run costs in the Console

A `Proposal` groups related YAML documents in dependency order, such as a new `Function`, the agent update referencing it, and the trigger binding. The documents in the Proposal are applied only after a space admin approves it.

### Before approval

Open **Learners** in your space (or an agent's **Learning** tab) and pick **Review** on a pending Proposal. If any target resource changed after the Proposal was opened, the Console marks it `Outdated` and disables **Approve**. Otherwise it runs a dry run against current state.

When a Proposal binds a trigger to a Function, the header displays two estimates under **What it can save**. **Cost per run** puts the measured average of recent trigger runs beside an estimate for running the Function without the agent's model. **Saves about** multiplies that difference by trigger cadence; the estimate assumes the Function becomes `active` and finishes matching runs without fallback.

Open any row under **Changes** to read syntax-highlighted TypeScript for a new Function or a line-by-line **YAML diff** for an edited resource. At the bottom, **The learner's reasoning** explains why the learner proposed the change and links straight to the learner transcript (**Open the learner session**). Denying a Proposal prompts for a short written reason that the learner sees on its next run.

### Durable acceptance

Choosing **Approve** starts an acceptance job that applies each document in order using revision checks. While Packages compile or resources apply, the Proposal stays visible with status `Applying`. If a document is refused, the job pauses on that step with the error message rather than silently dropping it, and server restarts resume from the last recorded step.

### After approval

Once the Function handles live triggers, the Proposal page and the Function overview page show measured run costs alongside estimated savings. On an accepted Proposal, **Saved so far** compares runs that finished without fallback against the pre-Function average, while **Cost per run now** (or **Cost per run on trial**) reports measured runs. On the Function overview page, **Use** counts `Invocations`, `Failures`, and `Fallbacks`, and **Evidence** links each source session and sequence number directly to `#seq-N` in that transcript.

## The `trial` and `active` lifecycle

Newly proposed Functions start in `trial`.

1. Editing a Function's source creates a new revision in `trial` and zeros its revision counters.
2. During `trial`, a bound trigger executes the Function first and hands its output to the agent's model to check and reply, testing the code against live inputs.
3. After enough clean `trial` runs (the shipped learner playbook tells the learner to wait for at least 3 passing runs with no errors, fallbacks, or negative ratings), the learner can call `activate({ function, revision })` on that revision. Activation fails if the Function changed since it was read, and a learner never activates a `deprecated` Function. Space admins can activate or deprecate any revision directly at any time.
4. Once `active`, matching trigger runs that succeed finish without calling the agent's model. Errors or `escalate(reason)` calls fall back to the agent's model and increment `fallbacks`.

## Reverting the latest learner run

If a learner pass wrote unhelpful Memory notes or noisy Proposals, a space admin can undo it from **Recent runs** on the learner's Agent page with **Revert run** (`POST /v1/sessions/{id}/revert-learner-run`).

Automatic revert succeeds only when all four conditions hold:

- The session is the learner's most recent closed run and no learner run is active.
- None of the run's Proposals were approved.
- The learner curates at most one Memory.
- No conflicting Memory edits landed after that run and the run's commits can be attributed cleanly.

Reverting appends a reversal commit to the curated Memory (keeping both commits in Git history), puts archived inbox items back, deletes the learner session and its unapproved Proposals, and resets the fact cursor to zero. Candidate notes dropped into other memories stay outside the revert.

## What ships in v0.1.50 and what is planned

| Capability | Shipped in v0.1.50 | Not shipped in v0.1.50 |
| --- | --- | --- |
| Memory | Git-backed `Memory` resources, `@submilli/memory`, 4 KiB prompt overview and index injection, Console Memory browser, and human-note protection | Semantic search or embeddings over Memory, per-end-user Memory keyed by chat identity (use KV or Volumes instead), and remote Git mirroring |
| Functions and triggers | `Function` resources (`trial`, `active`, `deprecated`), `@functions`, `call_function`, schedule, webhook, and API trigger runs that can finish without the agent's model, model fallback, and `#seq-N` Evidence links | Shadow mode, canary rollouts, offline re-execution of past transcripts, and passing a summary of prior external effects to fallback turns |
| Learners and Proposals | Dreamer and Researcher `learner` agents, node-managed fact cursors, multi-document Proposals with durable acceptance, pre-approval and post-approval cost views, and latest-run revert | Per-space or per-learner spend budgets (per-run token limits still apply) and turn-level automatic model tiering (use `submilli:llm` inside code instead) |

## Next steps

- Review how permissions, credentials, uploads, and approvals govern both agents and Functions in [Security, permissions, and approvals](/docs/agents/security/).
- Connect a coding agent to inspect Functions, Memory, and transcripts from your editor in [Connect Claude Code, Cursor, or Codex over Workspace MCP](/docs/agents/workspace-mcp/).
- Run your first agent in the [Quickstart](/docs/agents/quickstart/).
