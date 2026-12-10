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
  contentHash: "55363a014155600bca59ac3e0b15cc40403576bec134bc2526893ef9670d123c"
  confirmedAt: "2026-12-07T22:37:04.923Z"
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
2. Check **What it can save** when the Proposal binds a Function to a `Trigger`. **Cost per run** compares the measured average of recent closed model runs (up to the last 10 fully priced runs, with at least 3 runs required) against the estimated spend without the agent's model. **Saves about ... a month** multiplies that gap by the trigger schedule.
3. Read **Why this change** and **Check before you approve**. Click **Read full reasoning** or **Open the learner session** to jump straight to the sessions the learner cited.
4. Read the expanded **Changes** list. Proposals bundle related YAML documents in dependency order, such as a new `Function`, the `Agent` edit adding it to `spec.functions`, and the `Trigger` update setting `spec.run.function`. Inspect the TypeScript (`export function run(...)`) and each YAML diff.

## Approve or deny the Proposal

Use the decision bar at the bottom of the Proposal:

- Click **Approve** to start durable acceptance. Status changes to **Applying** while the server compiles the Function and writes each document in dependency order with revision checks. If a step fails, acceptance stops there and shows the error. Server restarts pick up from the last finished step.
- Click **Deny** when the change is not ready. You must fill in **Why do you deny it? The learner reads this.** The server records your note as feedback so the learner adjusts on its next run.

## Compare revisions in Track record and Side by side

Once a Proposal finishes applying, go to **Agents** -> `<your-agent>` -> **Activity** to see what changed in production.

**Track record** breaks down outcomes, ratings, duration, and spend by agent revision. Choose **Compare with revision X** under **Revisions** to check if spend or error rates moved after the change.

If you want to inspect two individual runs directly, open **Side by side** and pick one **Before the change** session and one **After the change** session. Both timelines line up next to each other so you can spot the exact step where tool calls or outputs differed.

## Monitor trial runs, activation, and fallbacks

New and edited `Function` revisions start in `trial`. Each bound trigger run executes the Function code first and hands the output to the agent's model to verify. Under **Learning** -> **Functions**, click the Function to check `Invocations`, `Failures`, `Fallbacks`, recent runs, and **Evidence** links (`<session-id> · #12`) back to the source transcript.

After 3 clean trial runs with no errors, fallbacks, or negative ratings (the default learner playbook threshold), the learner calls `activate({ function, revision })` to promote it to `active`. Space admins can also promote a revision directly with **Activate** or `POST /v1/spaces/{space}/functions/{name}/activate`.

An `active` Function finishes matching trigger runs without calling the agent's model. **Saved so far** on the Function and Proposal pages compares those runs against the pre-Function average. Any thrown error, bad argument, denied Capability, or `escalate(reason)` increments `Fallbacks` and lets the agent's model finish the turn.

## Verify the live Function

Check that the approved Function handles real trigger traffic:

1. Under **Learning** -> **Proposals**, check that the Proposal is **Applied** and all steps succeeded.
2. Start a live run (click **Run now** on a schedule trigger, or send a test event to a webhook or API trigger).
3. Open **Learning** -> **Functions** -> `<function-name>` and check that `Invocations` went up while `Failures` stayed at zero. Open the new session under **Recent sessions** to verify that a `trial` run passed model review or an `active` run completed without calling the agent's model.

## Roll back a Function or revert a learner run

Choose the undo path that matches the problem:

- To stop future learner runs while keeping existing config, turn **Learning** off under **Agents** -> `<your-agent>` -> **Learning**. That writes `spec.learning: disabled` and pauses the learner's triggers.
- To take a Function off live traffic, open **Learning** -> **Functions** -> `<function-name>`, choose **More actions** -> **Deprecate function** (or call `POST /v1/spaces/{space}/functions/{name}/deprecate`), and drop `spec.run.function` from the `Trigger`. Learners cannot reactivate a `deprecated` Function.
- To undo the latest learner pass (Memory commits, unapproved Proposals, and the learner's read watermark so the next run rereads that evidence), open **Learning** -> **Learners**, select the learner, and click **Revert run** under **Recent runs** (`POST /v1/sessions/{id}/revert-learner-run`). Automatic revert succeeds only when that run is the learner's most recent closed session, no learner run is open, none of its Proposals were approved, the learner curates at most one Memory, and no conflicting Memory edits landed afterward.

## Next steps

- Understand the full Memory -> Skills -> Functions model and learner cursors in [How agents learn](/docs/agents/learning/).
- Look up the Proposal and Function MCP tools in [Workspace MCP tools](/docs/agents/reference/workspace-mcp/).
- Check the REST endpoints for Proposals, Function activation, and learner reverts in [HTTP API](/docs/agents/reference/api/).
