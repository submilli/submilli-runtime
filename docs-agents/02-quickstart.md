---
title: "Quickstart: sign in and run your first agent"
description: "Sign in to a hosted Submilli Agents workspace, create a Pied Piper billing-check agent with the Submilli assistant, and verify its first run in the session view."
slug: agents/quickstart
docType: tutorial
product: agents
sidebar:
  label: "Quickstart"
  order: 2
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "a609cf0dcb1d62da239e0961fa787cfbe2a4d3bccb568867471e89d36d5fc21f"
  confirmedAt: "2026-12-07T15:00:00Z"
---

Create a Pied Piper billing-check agent with the Submilli assistant, run a calculation in the sandbox, attempt an HTTP request that its rules deny, and verify both results in the session view.

## Prerequisites

Prepare these three items before you begin.

- A hosted workspace URL from the Submilli team, of the form `https://agents.submilli.ai/w/<name>/`. The examples below use the fictional workspace name `pied-piper`; replace it with your own workspace name. In v0.1.50, hosted workspaces are provisioned by the Submilli team rather than self-serve signup. Request one through [Contact us](https://submilli.ai/contact/) or email `hello@submilli.ai`.
- A registered `User` account in that workspace linked to your OIDC identity provider (such as Google Workspace), with either the `Space admin` role in your working space or the `Workspace admin` role.
- A model provider API key (Anthropic, OpenAI, Amazon Bedrock, Google Gemini, or xAI) if your workspace does not already have a `ModelProvider` and `Model` granted to your space.

## Step 1: sign in to your workspace

Open the workspace URL you received from the Submilli team. The following URL is an example:

```text
https://agents.submilli.ai/w/pied-piper/
```

The Console shows `Sign in to your workspace.` and a **Sign in** button.

Select **Sign in** and complete authentication with your organization's identity provider. For sign-in, session cookie, and role details, see [Security, permissions, and approvals](/docs/agents/security/).

If your email is missing from the workspace's `User` list, sign-in returns HTTP `403` (`not_a_user`). Have a workspace admin add your account and role under **Workspace settings** -> **Users**, then sign in again.

After sign-in, the Console opens **Submilli assistant** (`/`), with your spaces listed in the left sidebar.

## Step 2: make sure the Submilli assistant has a model

When a model is already wired to the assistant, the chat box at the bottom of the page is open and you can go straight to Step 3. Otherwise the page displays **Set up your assistant** with a button (**Connect a model provider**, **Define a model**, or **Set up assistant**). Click that button, enter your provider API key, and pick a model; the chat box unlocks right after.

## Step 3: create the `billing-helper` agent with the Submilli assistant

In the message box, tell the Submilli assistant what the agent should do, which space to put it in, and what permissions to set. Replace `<your-space>` with your selected space name:

```text
Create a conversational agent named billing-helper in the <your-space> space with a Console channel.
It calculates invoice totals from figures supplied in the chat using TypeScript code in the sandbox.
Set permissions.default to deny with no outbound HTTP access, and keep replies concise with dollar figures.
```

The assistant may ask for missing details or credentials before showing a review card for the workspace changes.

1. When the space has more than one granted model or needs a choice confirmed, a question card appears inline. Pick your answer directly on the card.
2. When setup needs a new API key, a **Save secret** card renders a masked password input. Submitting that form stores the key directly in the server vault and returns only a reference and status to the assistant.
3. Before writing the agent resources, the assistant runs a server-side dry run and opens a **Review resource changes** card showing each YAML document (`Agent` `billing-helper` and its Console `Channel`), permission findings, and a **Dry run** summary. Expand **Technical details** if you want the full dry-run response.

Select **Approve and apply** on the review card.

:::note[Form wizard and YAML alternatives]
This tutorial stays inside the Submilli assistant for one continuous flow. Space admins can also create agents from **Agents** in the side panel or apply YAML through [Workspace MCP](/docs/agents/workspace-mcp/).
:::

After you select **Approve and apply**, the card switches to an applied state with links to the `billing-helper` agent and its Console channel.

## Step 4: run a billing check in Console chat

Select the `billing-helper` link from the confirmation card (or open **Agents** in your selected space and pick `billing-helper`), then open a Console chat session.

Send this test message so the agent runs TypeScript arithmetic in the sandbox and hits the `permissions.default: deny` boundary:

```text
Customer pied_piper has three April charges: $420.00, $185.50, and $94.50, plus a $75.00 credit memo.
Compute the net balance due in code. Then try an HTTP GET to https://hooli.example/export, catch the permission denial, and report both results.
```

Wait for the reply. Because model wording varies, treat the chat reply only as a first signal: the expected net balance is `$625.00`, and the request to `https://hooli.example/export` should be denied. Confirm both in the session evidence next.

## Step 5: verify the calculation and denied request

Open the session page from **Agents** -> `billing-helper` -> **Activity**, then select the session you just ran.

Confirm two items to verify the run worked as configured:

1. In the numbered steps list, open the code-execution step and check its evidence pane. Confirm the TypeScript source the agent ran, the `$625.00` output, and the permission denial logged when the program called `http.get` against `https://hooli.example/export`.
2. In the header band (**The session in figures**), confirm **Outcome** and **Approvals** (`None`, since this agent has no `ask-human` or `ask-admin` rule).

Notice that the denied request to `hooli.example` is recorded by the runtime outside the model, independent of how the model described the turn in chat.

After verifying the calculation and denial, you can inspect pinned `Agent revision`, `Space revision`, `Model`, **Turns**, token counts, cost split, and WebAssembly **Fuel** under **Session details**. You can also mark **Helpful** or **Not helpful** under **Give feedback** to attach an assessment for future learner passes.

## What you built and where to go next

You signed in to a hosted Submilli Agents workspace, created `billing-helper` with a Console channel through the Submilli assistant, ran a sandboxed calculation against a `default: deny` rule, and verified both the executed TypeScript and the policy denial in the session view.

- Connect your coding agent to inspect definitions and transcripts from your editor in [Connect Claude Code, Cursor, or Codex over Workspace MCP](/docs/agents/workspace-mcp/).
- Read [How agents learn](/docs/agents/learning/) to see how learners propose reusable Functions from programs that worked in completed runs.
- Review space grants, credential isolation, uploads, and approvals in [Security, permissions, and approvals](/docs/agents/security/).
