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

In Submilli Agents, chat, autonomous and external agents you create ship with learning turned on by default (`spec.learning`). As an agent finishes real runs, its Learner inspects transcripts, failures, and feedback, then opens a `Proposal` when a repeating task can move into tested TypeScript code (`kind: Function`) or sharper instructions. Nothing in a Proposal changes your agent or trigger until a **Space admin** approves it.

For an [External Channel](/docs/agents/embedded-pi/#review-the-proposal), review the Function, Agent adoption and one input binding together. Pi handles trial review in the same session. The trigger examples below use the agent’s model.

Before you review a Proposal, confirm that you have:

- The **Space admin** role in the target Space (Space users can read Proposals, while approving, denying, activating, deprecating, and reverting learner passes require **Space admin**).
- An agent that has completed several runs and generated at least one pending Proposal under **Learning** → **Proposals**. See [Let it learn](/docs/agents/quickstart/#let-it-learn) for how to get started.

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

Go to **Learning** → **Proposals** in your Space (or click a pending Proposal in **Needs attention** on Space **Home**). The table starts on **Waiting for review**, showing the Proposal name, **Confidence** (`High`, `Medium`, `Low`), estimated monthly savings for trigger-bound Functions, **Status**, and expiry. Pending Proposals expire after 14 days.

Click **Review** to open a Proposal and check four things before you decide:

1. Check the header status and warning banners. The Console dry-runs the change set against current revisions right away. If a target resource changed after the learner opened the Proposal, **This proposal is outdated** appears and **Approve** is hidden. Watch as well for **Dry run failed** or **Not tested**.
2. Check **What it can save**. This is a projection for one trigger based on recent runs. **Cost per run** compares the average of recent fully priced model runs with the estimated cost of using the Function. The monthly estimate accounts for trigger frequency and the share of runs the Function covers.
3. Read **Why this change** and **Check before you approve**. Expand **Read full reasoning** or **Open the learner session**. Use [`get_proposal`](/docs/agents/reference/workspace-mcp/) to inspect the citations. For transcript sequences, use `read_transcript`. For an external execution, the opener with a live controller grant can [read the external session](/docs/agents/reference/api/#external-channel-sessions) with `GET /v1/sessions/{id}/external` and match `executions[].turn` to `external_execution`.
4. Read the expanded **Changes** list. Proposals bundle related YAML documents in dependency order, such as a new `Function`, the `Agent` edit adding it to `spec.functions`, and the `Trigger` update setting `spec.run.function`. Inspect the TypeScript (`export function run(...)`) and each YAML diff.

## Approve or deny the Proposal

At the bottom of the Proposal, pick one of two actions:

- **Approve** applies the Proposal durably. The status switches to **Applying** while the server compiles the Function and writes each resource in dependency order with revision checks. Any failure halts at that step and surfaces the error. If the server restarts mid-apply, it continues from the last completed write.
- **Deny** rejects the change. You have to enter a short note under **Why do you deny it? The learner reads this.** That note goes back to the learner on its next run.

## Compare revisions in Track record and Side by side

After the Proposal reaches **Applied**, open **Agents** → `<your-agent>` → **Activity** to watch real traffic.

**Track record** groups outcomes, ratings, runtime, and cost by agent revision. Pick **Compare with revision X** under **Revisions** to check whether cost or error rate actually moved.

To check individual sessions, switch to **Side by side** and select one **Before the change** run and one **After the change** run. Both timelines sit beside each other so you can see where tool calls or outputs diverged.

## Monitor trial runs, activation, and fallbacks

New Functions and edits that change `spec.source` or required tool contracts start in `trial`, where each bound trigger run executes the Function code first and hands the output to the agent's model to verify. Under **Learning** → **Functions**, click the Function to check `Invocations`, `Failures`, `Fallbacks`, recent runs and **Evidence**. Transcript citations link to a sequence such as `<session-id> · #12`. External citations show `<session-id> · Execution 1` without a transcript link. Manually authored Functions can have no citations.

The default learner instructions require at least three successful trial runs on the same revision, no failures or fallbacks, no human assessment of failure, and no unresolved review problems. The server does not enforce that threshold. It enforces these stage transitions:

| Action or edit | Resulting stage | Notes |
| --- | --- | --- |
| Create Function or change `spec.source` or required tool contracts | `trial` | Resets per-revision counters to zero |
| Edit `description` or `evidence` only (same `source`) | Preserves `trial`, `active`, or `deprecated` | Resets `invalid` to `trial` once the revised document compiles cleanly |
| Edit whose `spec.source` fails to compile | Rejected (no stage change) | Applying a non-compiling revision returns a compile error and leaves the existing `trial` or `active` revision unchanged |
| Unchanged operator-managed Function fails recompilation at startup | `invalid` | Recorded as `invalid` during startup declaration reconciliation and refused by both learner and admin activation until revised |
| Learner `activate({ function, revision })` | `trial` -> `active` (keeps `active`) | Requires the current revision and authority over the subject. Refuses `deprecated` and `invalid`. |
| Admin **Activate** (`POST .../activate`) | `trial` or `deprecated` -> `active` (keeps `active`) | Acts on the current revision (`{"revision": "..."}` required, unknown fields rejected). Refuses `invalid` |
| Admin **Deprecate** (`POST .../deprecate`) | `trial` or `active` -> `deprecated` (keeps `deprecated`) | Requires `{"revision": "..."}`. Refuses `invalid`. Blocks new invocations (existing open sessions retain their pinned Function revision until closed) |

An `active` Function can finish matching trigger runs without asking the agent's model to review the result. The code can still make permitted model calls. To test [human escalation](/docs/agents/learning/#decide-who-handles-an-exception), return a review result from code that makes no model calls. Check that your application receives it and that `Fallbacks` stays unchanged.

On a Trigger, a thrown error, bad argument, denied Capability or `escalate(reason)` increments `Fallbacks` and lets the agent's model finish the turn. On an External Channel, Pi stops on denial or budget exhaustion. Reconcile uncertain effects before continuing.

Realized savings appear under **Saved so far** on the Function and Proposal pages (separate from projected monthly savings). **Saved so far** sums `(baseline - measured cost)` across closed runs served by the Function, including `trial` runs at their real model-review cost (which can be negative until the Function graduates to `active`). Failed runs, active runs that fell back to the agent's model, and runs with missing price or usage data are excluded.

## Verify the live Function

Check that the approved Function handles real trigger traffic:

1. Under **Learning** → **Proposals**, check that the Proposal is **Applied** and all steps succeeded.
2. Start a live run (click **Run now** on a schedule trigger, or send a test event to a webhook or API trigger).
3. Open **Learning** → **Functions** → `<function-name>` and check that `Invocations` went up while `Failures` stayed at zero. Open the new session under **Recent sessions**. For a `trial` run, verify that the result passed model review. For an `active` run, verify that the Function finished without falling back to the agent’s model. The Function itself can still make permitted model calls.

## Roll back a Function or revert a learner run

To pause learning, turn **Learning** off under **Agents** → `<your-agent>` → **Learning**. This sets `spec.learning: disabled` on the subject agent and pauses its learner's triggers.

### Remove a Function from live traffic

1. Remove `spec.external.inputs.<type>.function` from every bound Channel input and `spec.run.function` from every bound trigger. Pausing a trigger leaves the binding in place and still allows manual **Run now** for schedules.
2. For an External Channel, open a fresh session and check for `unbound`. For a Trigger, run an enabled, unbound trigger and check that the agent completes the task through its model.
3. Under **Learning** → **Functions** → `<function-name>` → **More actions**, select **Deprecate function**. Learners cannot reactivate a deprecated Function.
4. For immediate cutoff, inspect [open sessions](/docs/agents/reference/api/#sessions-usechat-console-chat-and-executions) for pinned copies of the Function. Cancel active turns and close affected sessions. Filtering by Function alone misses sessions that have not called it.

### Undo a learner run

:::caution[Reverting a learner run deletes its session and transcript]
**Revert run** permanently deletes that learner session and its transcript along with rolling back its Memory commits, unapproved Proposals, and read watermark. Export or inspect anything you need from the learner transcript before reverting.
:::

Open **Learning** → **Learners**, select the learner, and click **Revert run** under **Recent runs** (`POST /v1/sessions/{id}/revert-learner-run`). Automatic revert succeeds only when that run is the learner's most recent closed session, no learner run is open, none of its Proposals were approved, the learner curates at most one Memory, and no conflicting Memory edits landed afterward.

## Next steps

- Understand the full Memory → Skills → Functions model and learner cursors in [How agents learn](/docs/agents/learning/).
- Look up the Proposal and Function MCP tools in [Workspace MCP tools](/docs/agents/reference/workspace-mcp/).
- Check the REST endpoints for Proposals, Function activation, and learner reverts in [HTTP API](/docs/agents/reference/api/).
