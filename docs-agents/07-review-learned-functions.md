---
title: "Review learned Functions"
description: "Inspect learner Proposals, compare revisions in Track record and Side by side, approve a Function onto a Trigger, watch fallbacks, and roll back if needed."
slug: agents/review-learned-functions
docType: how-to
product: agents
sidebar:
  label: "Review learned Functions"
  order: 7
---

In Submilli Agents, chat and autonomous agents you create ship with learning turned on by default (`spec.learning`). As an agent finishes real runs, its Learner inspects transcripts, failures, and feedback, then opens a `Proposal` when a repeating task can move into tested TypeScript code (`kind: Function`) or sharper instructions. Nothing in a Proposal changes your agent or trigger until a **Space admin** approves it.

Before you review a Proposal, confirm that you have:

- The **Space admin** role in the target Space (Space users can read Proposals, while approving, denying, activating, deprecating, and reverting learner passes require **Space admin**).
- An agent that has completed several runs and generated at least one pending Proposal under **Learning** -> **Proposals**.

## Use your coding agent

When your coding agent is connected over [Workspace MCP](/docs/agents/workspace-mcp/) with `proposals:read` (plus `proposals:decide` and `resources:apply` if you want it to approve after you say go), use this prompt to inspect pending Proposals from your terminal.

```text agent-prompt
Read https://submilli.ai/docs/agents/review-learned-functions/ and
https://submilli.ai/docs/agents/reference/workspace-mcp/ as the source.

Ask me for my space name. Call list_proposals with state "pending" for that
space, then call get_proposal for each pending proposal I want to inspect.
Summarize the learner's rationale, target resources, TypeScript code diff,
and any permissions the Function requires.

Do not call approve_proposal or deny_proposal until I explicitly confirm which
proposal to approve or give you a denial reason. After approval, poll
get_proposal until application progress finishes and report each step outcome.
```

Once a Proposal finishes applying, complete [Verify the live Function](#verify-the-live-function).

## Inspect a pending Proposal in the Console

Go to **Learning** -> **Proposals** in your Space (or click a pending Proposal in **Needs attention** on Space **Home**). The table starts on **Waiting for review**, showing the Proposal name, **Confidence** (`High`, `Medium`, `Low`), estimated monthly savings for trigger-bound Functions, **Status**, and expiry (Proposals expire after 14 days).

Click **Review** to open a Proposal and check four things before you decide:

1. Check the header status and warning banners. The Console dry-runs the change set against current revisions right away. If a target resource changed after the learner opened the Proposal, **This proposal is outdated** appears and **Approve** is hidden. Watch as well for **Dry run failed** or **Not tested**.
2. Check **What it can save** when the Proposal binds a Function to a `Trigger` (projected monthly savings). **Cost per run** compares the measured average of recent closed model runs (up to the last 10 fully priced runs, with at least 3 required) against the estimated run cost without the agent's model. **Saves about ... a month** multiplies that per-run gap by estimated runs per month (from the schedule or the past 30 days of webhook runs) and by **coverage** (the share of runs in the evidence window that the Function cites).
3. Read **Why this change** and **Check before you approve**. Click **Read full reasoning** to expand the learner's full rationale inline, or click **Open the learner session** to open the learner run that created the Proposal. For a pending new-Function Proposal, the Console displays the TypeScript source without clickable **Evidence** links; to inspect cited `{ session, sequence }` evidence before approving, read the Proposal payload (`get_proposal` over Workspace MCP or `GET /v1/spaces/{space}/proposals/{name}`) and inspect each referenced session through authorized transcript reads (`read_transcript` or `GET /v1/sessions/{id}/transcript`). Once the Function is applied, clickable **Evidence** links (`<session-id> · #12`) appear on the Function detail page under **Learning** -> **Functions** -> `<function-name>` for viewers with session-read access.
4. Read the expanded **Changes** list. Proposals bundle related YAML documents in dependency order, such as a new `Function`, the `Agent` edit adding it to `spec.functions`, and the `Trigger` update setting `spec.run.function`. Inspect the TypeScript (`export function run(...)`) and each YAML diff.

## Approve or deny the Proposal

At the bottom of the Proposal, pick one of two actions:

- **Approve** applies the Proposal durably. The status switches to **Applying** while the server compiles the Function and writes each resource in dependency order with revision checks. Any failure halts at that step and surfaces the error; if the server restarts mid-apply, it continues from the last completed write.
- **Deny** rejects the change. You have to enter a short note under **Why do you deny it? The learner reads this.** That note goes back to the learner on its next run.

## Compare revisions in Track record and Side by side

After the Proposal reaches **Applied**, open **Agents** -> `<your-agent>` -> **Activity** to watch real traffic.

**Track record** groups outcomes, ratings, runtime, and cost by agent revision. Pick **Compare with revision X** under **Revisions** to check whether cost or error rate actually moved.

To check individual sessions, switch to **Side by side** and select one **Before the change** run and one **After the change** run. Both timelines sit beside each other so you can see where tool calls or outputs diverged.

## Monitor trial runs, activation, and fallbacks

New Functions and edits that change `spec.source` start in `trial`, where each bound trigger run executes the Function code first and hands the output to the agent's model to verify. Under **Learning** -> **Functions**, click the Function to check `Invocations`, `Failures`, `Fallbacks`, recent runs, and **Evidence** links (`<session-id> · #12`, which can be empty for manually authored Functions) back to cited source transcripts.

Stage transitions follow fixed rules:

| Action or edit | Resulting stage | Notes |
| --- | --- | --- |
| Create Function or change `spec.source` | `trial` | Resets per-revision counters to zero |
| Edit `description` or `evidence` only (same `source`) | Preserves `trial`, `active`, or `deprecated` | Resets `invalid` to `trial` once the revised document compiles cleanly |
| Edit whose `spec.source` fails to compile | Rejected (no stage change) | Applying a non-compiling revision returns a compile error and leaves the existing `trial` or `active` revision unchanged |
| Unchanged operator-managed Function fails recompilation at startup | `invalid` | Recorded as `invalid` during startup declaration reconciliation and refused by both learner and admin activation until revised |
| Learner `activate({ function, revision })` | `trial` -> `active` (keeps `active`) | Refuses `deprecated` and `invalid`; default learner policy waits for at least 3 clean trial runs with zero failures, fallbacks, or negative ratings |
| Admin **Activate** (`POST .../activate`) | `trial` or `deprecated` -> `active` (keeps `active`) | Acts on the current revision (`{"revision": "..."}` required; unknown fields rejected); refuses `invalid` |
| Admin **Deprecate** (`POST .../deprecate`) | `trial` or `active` -> `deprecated` (keeps `deprecated`) | Requires `{"revision": "..."}`; refuses `invalid`; blocks new invocations (existing open sessions retain their pinned Function revision until closed) |

An `active` Function finishes matching trigger runs without calling the agent's model. Any thrown error, bad argument, denied Capability, or `escalate(reason)` increments `Fallbacks` and lets the agent's model finish the turn.

Realized savings appear under **Saved so far** on the Function and Proposal pages (separate from projected monthly savings). **Saved so far** sums `(baseline - measured cost)` across closed runs served by the Function, including `trial` runs at their real model-review cost (which can be negative until the Function graduates to `active`). Failed runs, active runs that fell back to the agent's model, and runs with missing price or usage data are excluded.

## Verify the live Function

Check that the approved Function handles real trigger traffic:

1. Under **Learning** -> **Proposals**, check that the Proposal is **Applied** and all steps succeeded.
2. Start a live run (click **Run now** on a schedule trigger, or send a test event to a webhook or API trigger).
3. Open **Learning** -> **Functions** -> `<function-name>` and check that `Invocations` went up while `Failures` stayed at zero. Open the new session under **Recent sessions** to verify that a `trial` run passed model review or an `active` run completed without calling the agent's model.

## Roll back a Function or revert a learner run

Choose the undo path that matches the problem:

- **Pause future learner runs** while keeping existing config: turn **Learning** off under **Agents** -> `<your-agent>` -> **Learning**. That writes `spec.learning: disabled` and pauses the learner's triggers.
- **Take a Function off live traffic safely:** Never deprecate a Function while any trigger still references it, and do not rely on pausing a trigger (`spec.disabled: true`) as a substitute for unbinding. A disabled trigger retains its `spec.run.function` binding while dropping scheduled ticks and webhook matches, rejecting API starts, and still permitting manual schedule **Run now** runs, so deprecating a still-bound Function breaks the trigger as soon as traffic resumes. Follow this order:
  1. Remove `spec.run.function` from every `Trigger` bound to the Function first. (If you intentionally pause a trigger with `spec.disabled: true` during an incident, note that scheduled ticks and webhook deliveries will be dropped and API starts rejected until you unbind and re-enable it.)
  2. Run one enabled, unbound trigger (or verify live traffic) and confirm the agent completes cleanly through the model path.
  3. Only then deprecate the Function under **Learning** -> **Functions** -> `<function-name>` -> **More actions** -> **Deprecate function** (or call `POST /v1/spaces/{space}/functions/{name}/deprecate` with `{"revision": "..."}`). Learners cannot reactivate a `deprecated` Function. Note that deprecation blocks new invocations while existing open sessions keep their pinned Function revision until closed; if you need immediate cutoff, enumerate open sessions (`GET /v1/spaces/{space}/sessions?status=open`, since `function=<name>` matches recorded invocations only), inspect pinned `functions` in each session detail (`GET /v1/sessions/{id}`), and close affected sessions (`POST /v1/sessions/{id}/close`) or cancel active turns first.

:::caution[Reverting a learner run deletes its session and transcript]
**Revert run** permanently deletes that learner session and its transcript along with rolling back its Memory commits, unapproved Proposals, and read watermark. Export or inspect anything you need from the learner transcript before reverting.
:::

- **Undo the latest learner pass:** Open **Learning** -> **Learners**, select the learner, and click **Revert run** under **Recent runs** (`POST /v1/sessions/{id}/revert-learner-run`). Automatic revert succeeds only when that run is the learner's most recent closed session, no learner run is open, none of its Proposals were approved, the learner curates at most one Memory, and no conflicting Memory edits landed afterward.

## Next steps

- Understand the full Memory -> Skills -> Functions model and learner cursors in [How agents learn](/docs/agents/learning/).
- Look up the Proposal and Function MCP tools in [Workspace MCP tools](/docs/agents/reference/workspace-mcp/).
- Check the REST endpoints for Proposals, Function activation, and learner reverts in [HTTP API](/docs/agents/reference/api/).
