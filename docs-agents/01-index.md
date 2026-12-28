---
title: "What is Submilli Agents?"
description: "Submilli Agents runs AI agents on your business systems. AI works out a task, your team approves the code, and code handles the repeat runs under your rules."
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

Submilli has two products. Submilli Agents is the managed one. It runs on [Submilli Runtime](/docs/runtime/), the open-source runtime for the code your agent writes.

## Get access and sign in

Choose how to start:

- **Hosted workspace.** [Request a workspace](https://submilli.ai/contact/). The free-to-try plan includes 100 trillion CPU operations and requires a credit card up front.
- **Self-hosted and free.** Run open-source [Submilli Runtime](/docs/runtime/) (Apache-2.0) on your own servers. It needs no Submilli account.

To sign in to a hosted workspace:

1. Open the workspace link in your invitation. It looks like `https://agents.submilli.ai/w/<workspace>/`.
2. Select **Sign in with Google** or **Sign in with Microsoft** if your workspace offers it.
3. Choose the account whose email matches your invitation.

Can’t sign in? [Fix sign-in problems](/docs/agents/quickstart/#troubleshoot-setup).

## At a glance

| Topic | Submilli Agents | Submilli Runtime |
| --- | --- | --- |
| What it is | A managed workspace for AI agents on your business systems | The open-source runtime for the code your agent writes |
| Choose it when | You want chat, schedules, approvals and learning in one place | You already have an agent framework and want a sandbox and rules for its code |
| What starts a run | Chat, Slack, a schedule, a webhook or an API call | Your app or framework, over HTTP, MCP or the CLI |
| Where it runs | Submilli’s cloud by default. [Bring your own cloud (BYOC)](/docs/agents/deploy-byoc/) is optional on Enterprise | Your own servers |
| Learning | Turns repeated work into code your team approves | Not included |
| After a server restart | Finished steps are not repeated. [Durable execution](/docs/agents/security/#single-node-durability-and-crash-recovery) is on by default | Finished steps are not repeated once you [turn on durable execution](/docs/runtime/reference/run-recovery/) |
| Price | Pay as you go, free to try with 100 trillion CPU operations. Enterprise has a $5,000/month minimum, metered by compute, and adds optional BYOC, self-hosted code execution and model-free (deterministic) agents. [See pricing](https://submilli.ai/pricing/) | Free, Apache-2.0 |

## What can an agent do?

Imagine your team needs weekly release notes every Friday. An agent can gather the changes from your repositories and issue tracker, then give you one draft to review before it reaches the team.

| What you decide | What happens on a run |
| --- | --- |
| Which sources to use | The agent reads merged pull requests and linked issues from the projects you allow. |
| What to produce | It writes and runs code to group changes by product area, then drafts the release notes. |
| Who can publish | A rule holds the Slack post for your approval. If you decline, the draft stays unpublished. |

Start in chat to refine the notes. Then create an autonomous agent, which works without a chat, and [give it a schedule](/docs/agents/channels-and-triggers/#cron-schedule-trigger) so it starts every Friday.

## How do you check its work?

Take an agent that drafts weekly release notes and asks before posting them to Slack.

- Each program runs in its own sandbox. The runtime checks [permissions](/docs/agents/permissions-and-approvals/) outside the AI model. If an issue tells the agent to post in a different channel, your rules still apply.
- A rule can hold the Slack post until someone approves it.
- The [session record](/docs/agents/security/#audit-evidence-and-session-transcripts) shows the code, program results and approval decisions behind the draft. It does not list each allowed call, or a blocked call that the program handled itself.

## When can it run without a model?

Approved code can take over the repeated part of a task in four steps.

1. A [Learner](/docs/agents/learning/), a second agent, reviews completed runs and proposes code for repeated work, such as grouping changes by product. That code is called a Function.
2. An admin of the [Space](/docs/agents/reference/concepts/#spaces-and-declarative-yaml), the group your agent belongs to, reviews and approves it.
3. The Function runs on live work while the agent’s model checks the results. These are trial runs.
4. When the trials pass, the Learner can make the Function active without a second approval. The schedule linked to it then runs the code without calling the agent’s model.

Grouping changes by an existing product label needs no model. Code first means the agent’s model takes the cases the code can’t handle. Model free means a person takes them.

| Topic | Code first | Model free |
| --- | --- | --- |
| Who handles it | The agent’s model tries to identify the product from the linked issue | The code sends the change to a person |
| Model call | Yes, under your permission rules | None for this decision |
| What comes next | The Learner can propose a rule for your team to review | Your team decides, and can change the rule |

A Function’s own code can still call a model if your rules allow it. An error, a resource limit or an `escalate(reason)` call in that code hands the task back to the agent’s model. Chat always starts with a model.

## Find your next step

- [Create your first agent](/docs/agents/first-agent/)
- [Start runs from Slack, a schedule, a webhook or an API call](/docs/agents/channels-and-triggers/)
- [Connect tools](/docs/agents/tools-and-mcp/) and [set permissions](/docs/agents/permissions-and-approvals/)
- [Review learned code](/docs/agents/review-learned-functions/)
- [Compare the two products in detail](/docs/agents/reference/concepts/#submilli-agents-vs-open-source-submilli-runtime)
- [Request a workspace](https://submilli.ai/contact/)
