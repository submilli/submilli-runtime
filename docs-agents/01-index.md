---
title: "What is Submilli Agents?"
description: "Submilli Agents is a workspace where AI agents write and run code using only the tools you allow. After approval and live trials, matching triggers can run the code directly."
slug: ""
docType: explanation
product: agents
sidebar:
  label: "What is Submilli Agents?"
  order: 1
hero:
  title: "What is Submilli Agents?"
---

[**Create your first agent** · 5 min\
Check a balance from sample charges and see the code that calculated it.](/docs/agents/first-agent/)

Start by describing a task in chat. You can inspect each step and decide which actions need your approval.

## What can an agent do?

Imagine your team needs weekly release notes every Friday. An agent can gather the changes from your repositories and issue tracker, then give you one draft to review before it reaches the team.

| What you decide | What happens on a run |
| --- | --- |
| Which sources to use | The agent reads merged pull requests and linked issues from the projects you allow. |
| What to produce | It writes and runs code to group changes by product area, then drafts the release notes. |
| Who can publish | A rule holds the Slack post for your approval. If you decline, the draft stays unpublished. |

Start in chat to refine the release notes. When you’re happy with them, [set up a schedule](/docs/agents/channels-and-triggers/#cron-schedule-trigger) for an autonomous agent. It starts work every Friday morning without waiting for a chat message.

## How do you check its work?

Take an agent that drafts weekly release notes and asks before posting them to Slack. The runtime isolates the agent’s code and checks [permissions](/docs/agents/permissions-and-approvals/) on gated calls. Even if an issue tells the agent to post in a different channel, your rules still apply. Open the [session record](/docs/agents/security/#audit-evidence-and-session-transcripts) to see the code, program results and approval decisions behind the draft. The record has no separate entry for each allowed call or each denial the program catches.

## When can it run without a model?

Take an agent that drafts weekly release notes. A [Learner](/docs/agents/learning/) reviews completed runs and proposes code for work the agent repeats, such as fetching and grouping changes by product area.

A Space admin reviews and approves the code. The agent’s model checks the first live results. Once the Function is active, a schedule linked to it runs the code directly. If each change already has a product label, grouping by label can run without a model. If the code asks a model to classify a change, that call still runs under your permission rules. Errors, resource limits and `escalate(reason)` hand the task back to the agent’s model. Chat always starts with a model.

What if a change has no product label? For a fully deterministic agent, write a rule that sends the change to a person for review. For a self-healing workflow, let the model try to identify the product from the linked issue. A Learner can then propose a rule for your team to review.

[Compare Submilli Agents with open-source Submilli Runtime](/docs/agents/reference/concepts/#submilli-agents-vs-open-source-submilli-runtime) or [request a workspace](https://submilli.ai/contact/).
