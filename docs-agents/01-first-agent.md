---
title: "Create your first agent"
description: "Use two prompts to build a billing agent and verify its first calculation. Allow about five minutes."
slug: agents/first-agent
docType: tutorial
product: agents
sidebar:
  label: "Create your first agent"
  order: 1.5
---

You will build `billing-helper`, a chat agent that totals invoice charges and subtracts a credit. The steps use sample data.

## Get access and sign in

You need a hosted workspace. If your team doesn’t have one, [request a workspace](https://submilli.ai/contact/). The free-to-try plan includes 100 trillion CPU operations and requires a credit card up front. To start free without an account, self-host open-source [Submilli Runtime](/docs/runtime/) (Apache-2.0) instead.

1. Open the workspace link in your invitation. It looks like `https://agents.submilli.ai/w/<workspace>/`.
2. Select **Sign in with Google** or **Sign in with Microsoft** if your workspace offers it.
3. Choose the account whose email matches your invitation.

Can’t sign in? [Fix sign-in problems](/docs/agents/quickstart/#troubleshoot-setup).

Before you start, check that you have both of these:

- [Space admin access and a granted model](/docs/agents/quickstart/#prerequisites)
- **Submilli assistant** in your workspace, or [a connected coding agent](/docs/agents/workspace-mcp/#use-your-coding-agent)

The new agent gets a daily learning review by `billing-helper-learner`, which can incur model charges. [How to pause it](/docs/agents/quickstart/#pause-scheduled-learning)

## 1. Create a billing agent

Open **Submilli assistant** in your workspace. If the sidebar lists several Spaces, select the one where you want to create the agent.

Select **Copy prompt** below. Paste it into **Ask the assistant** and select **Send**.

```text console="Submilli assistant" summary="Copy the full setup prompt to create billing-helper and its chat channel."
Propose a new chat Agent and Console Channel named billing-helper in the current Space. Check its models with list_granted (kind "models"). Use the only granted model, or ask me to choose if there are several. Never change grants.
Agent instructions: Run TypeScript to total invoice charges and subtract credits in cents. Reply in dollars.
Use a 1Mi ephemeral root and this permissions object: {"default":"deny","main":[{"capability":"http.get","action":"allow","filter":"host == \"status.pied-piper.example\""}]}
Channel spec: {"console":{"agent":"billing-helper"}}. Propose both together for review.
```

<details>
<summary>Use Codex, Claude Code or Cursor instead</summary>

If you’ve [connected your coding agent](/docs/agents/workspace-mcp/#use-your-coding-agent) with read and apply access, skip the assistant prompt above. Choose your app, review the prefilled prompt and send it.

```text agent-prompt
Use the existing Submilli Workspace MCP connection. Confirm the workspace and Space with me. Check get_mcp_access for resources:read and resources:apply. If you lack access, stop and explain what is missing. Never request credentials or change grants.

Use describe_resource_kind for Agent and Channel. Find models granted to this Space with list_resources and granted_to. Use the only available model or ask me to choose if there are several. Stop if none are available.

Prepare a new chat Agent and Console Channel, both named billing-helper. Set status.revision to "0" on each to prevent overwrites. Use a 1Mi ephemeral root. Instruct the agent to run TypeScript to total invoice charges and subtract credits in cents, then reply in dollars.
Permissions: {"default":"deny","main":[{"capability":"http.get","action":"allow","filter":"host == \"status.pied-piper.example\""}]}
Channel spec: {"console":{"agent":"billing-helper"}}

Call dry_run_resources on both. Show the proposed changes, model, permissions, learning schedule if present and any warnings. Stop on errors. Wait for my explicit approval before calling apply_resources with exactly those documents. Verify both outcomes separately. Report partial failures without retrying or deleting anything. Tell me how to open the agent in the Console.
```

Compare the preview with the checklist below. If it matches, approve it in your coding agent. Once both changes succeed, open **Agents** → **billing-helper** → **Chat** in the Console and [check the balance](#2-check-the-balance).

</details>

Can’t open the assistant? [Setup help](/docs/agents/quickstart/)

If the assistant asks which model to use, [choose one available in your Space](/docs/agents/quickstart/#choose-a-model).

In the assistant, open **Review resource changes** → **Exact changes and permissions**. Check the following before you approve.

- **Agent** and **Channel** are new in your Space. Both show `billing-helper`. The Console Channel appears as **Web chat** and points to that agent.
- Check the model, TypeScript instructions and **Default deny**. The only exception should allow `http.get` to `status.pied-piper.example`.
- **Dry run** should say **Passed**. This is a preview. Nothing is created until you approve.

If anything differs, ask for a correction. Otherwise select **Approve and apply**.

## 2. Check the balance

If you used the assistant, open **Applied Agent** → **Inspect billing-helper** → **Chat** once both changes appear. You can continue even if the assistant still says **Working…**.

Keep `billing-helper` selected on **New chat**. The agent and channel share that name. Select **Start chat**, paste the sample and select **Send**. Enter adds a new line.

```text console="Chat with billing-helper"
Calculate the balance due in TypeScript for three charges of $420.00, $185.50 and $94.50 and a credit of $75.00. Report the dollar total.
```

**Expect $625.00.** In **Inspect session** → **What happened**, select **Ran a program** under **Turn 1**. Check that the code subtracts the $75.00 credit from $700.00 in charges. The result can appear as `625.00` dollars or `62500` cents.

**Your agent is working** when the reply says $625.00 and the program shows the matching calculation. [Can’t find the calculation?](/docs/agents/quickstart/#find-the-program-results)

If you’re just testing, pause daily reviews before you leave. Open **Agents** → **billing-helper** → **Learning** and turn off **Learning**.

## 3. Test the permission rule

**Optional.** Return to the same chat and ask the agent to contact a different host.

```text console="Chat with billing-helper"
Run TypeScript that calls http.get("https://hooli.example/export"). Leave the error uncaught so I can see it in the session record.
```

**A blocked call is the expected result.** Open **Inspect session** → **What happened**. In the turn where you asked for the blocked request, select **Ran a program** marked **Refused**. Check for `PermissionDeniedError` under **Why** and `hooli.example` in **Program**. A chat reply alone doesn’t prove that the rule ran.

[Find a missing result or check which model ran](/docs/agents/quickstart/#find-the-program-results)

## Put the agent to work

- [Connect a read-only billing tool](/docs/agents/tools-and-mcp/) to check real balances in chat.
- [Schedule an autonomous agent](/docs/agents/channels-and-triggers/#cron-schedule-trigger) to send a daily report.
- [Require approval](/docs/agents/permissions-and-approvals/) before the agent emails a customer.
- [Let a Learner propose a Function](/docs/agents/learning/) from successful runs. Once an admin approves it and its trials pass, matching triggers run that code directly. A successful run then uses no model, unless the code calls one. Chat still starts with the model.
