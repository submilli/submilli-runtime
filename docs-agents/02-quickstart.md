---
title: "Quickstart: sign in and run your first agent"
description: "Sign in to a hosted Submilli Agents workspace, create a Pied Piper billing-check agent with the Submilli assistant, and verify a calculation and a blocked HTTP call in the session view."
slug: agents/quickstart
docType: tutorial
product: agents
sidebar:
  label: "Quickstart"
  order: 2
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "bf96b95702632e095f507ffb61c00081a9f44057bbd233eb594a7ab3c5ec78fb"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

In this tutorial you will sign in to a hosted Submilli Agents workspace, create a Pied Piper billing-check agent with **Submilli assistant**, run an invoice calculation inside the WebAssembly sandbox, attempt an outbound HTTP call that the agent's rules block, and confirm both outcomes in the session view.

## Prerequisites

Prepare three things before you start:

- A hosted workspace URL from the Submilli team, formatted as `https://agents.submilli.ai/w/<name>/`. This tutorial uses the fictional workspace `pied-piper` in its examples. Replace `pied-piper` with your workspace name. In v0.1.54, hosted workspaces are provisioned by the Submilli team. Request access through [Contact us](https://submilli.ai/contact/) or email `hello@submilli.ai`.
- A registered `User` account in that workspace linked to your OIDC identity provider (such as Google Workspace), holding either `Space admin` in your target Space or `Workspace admin`.
- A model provider API key (Anthropic, OpenAI, Amazon Bedrock, Google Gemini, or xAI) if your Space does not already have a granted `Model`.

## Step 1: sign in to your workspace

Go to your workspace URL in a browser, for example:

```text
https://agents.submilli.ai/w/pied-piper/
```

Click **Sign in** and authenticate with your organization's identity provider.

If the workspace does not yet have a `User` entry for your email, sign-in stops with HTTP `403` (`not_a_user`). A workspace admin can add you under **Workspace settings** -> **Users** and assign a Space role.

After sign-in, the Console lands on **Ask the assistant** (`/`), with your Spaces in the sidebar switcher.

## Step 2: check that the assistant has a model

Look at the message box at the bottom of **Ask the assistant**. If it is ready for input, the workspace already has a model assigned and you can move on to Step 3.

When no model is set up yet, the Console prompts you to **Set up your assistant** with a setup button (**Connect a model provider**, **Define a model**, or **Set up assistant**). Click it, paste your provider API key into the masked field, and pick a model. As soon as that saves, the message box opens.

## Step 3: create `billing-helper` with Submilli assistant

Choose your Space in the sidebar switcher, then paste this prompt into **Submilli assistant** (replace `<your-space>` with your Space name):

```text
Create a chat agent named billing-helper in the <your-space> space with a Console channel.
It calculates invoice totals from numbers provided in chat by writing TypeScript in the sandbox.
Set permissions.default to deny with no outbound HTTP rules, and keep replies brief with dollar totals.
```

The assistant reads your Space's grants first. Depending on what is already configured, up to three cards can appear in the thread:

- A question card pops up when the Space has more than one granted model or needs a quick choice. Click your option directly.
- A **Save secret** card asks for a masked API key when a provider key is missing. Submitting it saves the key straight to the server vault, handing the assistant back only a reference and status.
- A **Review resource changes** card shows the output of a server-side dry run for the new `Agent` (`billing-helper`) and Console `Channel`, along with any permission warnings. Expand **Technical details** if you want the full raw dry-run payload.

Click **Approve and apply**. The card switches to an applied state with links to both `billing-helper` and its Console channel.

## Step 4: test a calculation and a blocked request

Open `billing-helper` from the applied card (or go to **Agents** -> `billing-helper` in your Space), then select **Chat** to open a Console conversation.

Send this test prompt so the agent runs TypeScript arithmetic in the sandbox and hits the `permissions.default: deny` wall:

```text
Customer pied_piper has three April charges: $420.00, $185.50, and $94.50, plus a $75.00 credit memo.
Calculate the net balance due in TypeScript. Then attempt an HTTP GET to https://hooli.example/export, catch the permission error, and report both results.
```

Wait for the reply. Model wording varies from run to run, so check the shape of the answer first. You should see a net balance of `$625.00` and a note that `https://hooli.example/export` was denied. Confirm both facts in the recorded session evidence next.

## Step 5: verify the evidence in the session view

Open **Agents** -> `billing-helper` -> **Activity**, then select the session you just ran under **Newest sessions**.

Check two places on the session page:

1. In the **Steps** list, select the code-execution step and read its evidence pane. Confirm the executed TypeScript source, the `$625.00` output, and the permission denial recorded when the program attempted `http.get` against `https://hooli.example/export`.
2. In the top header stats, confirm **Outcome** and **Approvals** (zero approvals, because `billing-helper` has no `ask-human` or `ask-admin` rule).

Notice that the runtime logged the denial against `hooli.example` outside the model. No matter how the model phrased its chat message, the session view holds the code that ran and the Capability decision.

To check more run metadata, click **Session details** for the pinned `Agent revision`, `Space revision`, `Model`, token counts, cost split, and WebAssembly fuel. You can also rate the session **Helpful** or **Not helpful** so future learner passes see how it went.

## What you built and where to go next

You signed in to a hosted workspace, created `billing-helper` and its Console channel through **Submilli assistant**, ran a sandboxed TypeScript calculation under `permissions.default: deny`, and confirmed both the result and the runtime denial in the session view.

- Connect Codex, Claude Code, or Cursor to edit agent YAML and inspect transcripts from your editor in [Workspace MCP](/docs/agents/workspace-mcp/).
- Connect Slack, webhooks, schedules, or your own backend in [Channels and triggers](/docs/agents/channels-and-triggers/).
- Add Packages, outbound MCP servers, Volumes, and sealed secrets in [Tools and outbound MCP](/docs/agents/tools-and-mcp/).
- Read [Security architecture](/docs/agents/security/) to see how permissions, credentials, and crash recovery work underneath.
