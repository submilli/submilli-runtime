---
title: "Review learned Functions"
description: "Inspect learner Proposals, compare revisions in Track record and Side by side, approve a Function onto a Trigger, watch fallbacks, and roll back if needed."
slug: agents/review-learned-functions
docType: how-to
product: agents
sidebar:
  label: "Review learned Functions"
  order: 7
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "02888b032a5973348e827d8d5e9dcfc19f807f194348120823b5a6a9fe8233b7"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

In Submilli Agents, user-managed chat and autonomous agents ship with learning turned on by default (`spec.learning`). As an agent finishes real runs, its Learner inspects transcripts, failures, and feedback, then opens a `Proposal` when a repeating task can move into tested TypeScript code (`kind: Function`) or sharper instructions. Nothing in a Proposal changes your agent or trigger until a Space admin approves it.

Before you review a Proposal, confirm that you have:

- `Space admin` role in the target Space (space users can read Proposals, while approving, denying, activating, deprecating, and reverting learner passes require `Space admin`).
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
2. Check **What it can save** when the Proposal binds a Function to a `Trigger`. **Cost per run** compares the measured average of recent closed model runs (up to the last 10 fully priced runs, with at least 3 runs required) against the estimated spend without the agent's model. **Saves about ... a month** multiplies that gap by the trigger schedule.
3. Read **Why this change** and **Check before you approve**. Click **Read full reasoning** or **Open the learner session** to jump straight to the sessions the learner cited.
4. Read the expanded **Changes** list. Proposals bundle related YAML documents in dependency order, such as a new `Function`, the `Agent` edit adding it to `spec.functions`, and the `Trigger` update setting `spec.run.function`. Inspect the TypeScript (`export function run(...)`) and each YAML diff.

## Approve or deny the Proposal

Use the decision bar at the bottom of the Proposal:

- Click **Approve** to start durable acceptance. Status changes to **Applying** while the server compiles the Function and writes each document in dependency order with revision checks. If a step fails, acceptance stops there and shows the error. Server restarts pick up from the last finished step.
- Click **Deny** when the change is not ready. You must fill in **Why do you deny it? The learner reads this.** The server records your note as feedback so the learner adjusts on its next run.

## Compare revisions in Track record and Side by side

Once a Proposal has been applied, go to **Agents** -> `<your-agent>` -> **Activity** to check how the new revision holds up against live traffic.

Open **Track record** to view session outcomes, helpfulness ratings, cost per session, duration from start to close, and average cost per revision. Under **Revisions**, pick **Compare with revision X** to check whether the update actually cut cost or failures.

Open **Side by side** when you want to put a **Before the change** session next to an **After the change** session. The page pairs their summary metrics with a step list for both runs and flags pairs whose tool calls took different paths so you can inspect the turn where behavior diverged.

## Monitor trial runs, activation, and fallbacks

New and edited `Function` revisions start in `trial` so the agent's model verifies early runs first.

While a revision stays on `trial`, a bound trigger runs the TypeScript code first and hands its return value to the agent's model for verification. Under **Learning** -> **Functions**, click the Function to watch its `Invocations`, `Failures`, and `Fallbacks`, check recent sessions, or follow `#seq-N` **Evidence** links back to the original transcript entries.

Once clean `trial` runs build up, the learner can graduate that exact revision from `trial` to `active` by calling `activate({ function, revision })`. The default learner instructions wait for at least 3 passing runs with zero errors, fallbacks, or negative ratings before promoting. As a Space admin, you can also click **Activate** on the Function page (or call `POST /v1/spaces/{space}/functions/{name}/activate`) yourself at any time.

Once `active`, matching trigger runs that succeed skip the agent's model. Both the Function page and the accepted Proposal show **Saved so far**, comparing measured runs against the pre-Function average. Whenever the code throws, fails validation, hits a denied Capability, or calls `escalate(reason)`, `Fallbacks` goes up and the agent's model finishes the turn.

## Roll back a Function or revert a learner run

Choose the undo path that matches the problem:

- To stop future learner runs while keeping existing config, turn **Learning** off under **Agents** -> `<your-agent>` -> **Learning**. That writes `spec.learning: disabled` and pauses the learner's triggers.
- To take a Function off live traffic, open **Learning** -> **Functions** -> `<function-name>`, choose **More actions** -> **Deprecate function** (or call `POST /v1/spaces/{space}/functions/{name}/deprecate`), and drop `spec.run.function` from the `Trigger`. Learners cannot reactivate a `deprecated` Function.
- To undo the latest learner pass (Memory commits, unapproved Proposals, and fact cursor), open the learner's Agent page -> **Recent runs** -> **Revert run** (`POST /v1/sessions/{id}/revert-learner-run`). Automatic revert succeeds only when that run is the learner's most recent closed session, no learner run is open, none of its Proposals were approved, the learner curates at most one Memory, and no conflicting Memory edits landed afterward.

## Verify the live Function

Confirm that an approved Function is active and behaving as expected on real trigger traffic:

1. Open the accepted Proposal under **Learning** -> **Proposals** and confirm its status is **Applied** with all document steps completed.
2. Trigger one live run (select **Run now** on the autonomous agent page for a schedule trigger, or send a test event to a webhook or API trigger).
3. Open **Learning** -> **Functions** -> `<function-name>` and confirm `Invocations` incremented while `Failures` stayed at zero. Open the new session under **Recent sessions** to check whether the `trial` model review succeeded or (once `active`) the turn finished without calling the agent's model.

## Next steps

- Understand the full Memory -> Skills -> Functions model and learner cursors in [How agents learn](/docs/agents/learning/).
- Look up the Proposal and Function MCP tools in [Workspace MCP tools](/docs/agents/reference/workspace-mcp/).
- Check the REST endpoints for Proposals, Function activation, and learner reverts in [HTTP API](/docs/agents/reference/api/).
