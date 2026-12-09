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
  contentHash: "d64b066f0df89114bff1140bb90f716deda5fad599760b4b2f01dffbc0a646e5"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

In this tutorial you will sign in to a hosted Submilli Agents workspace, create a Pied Piper billing-check agent with **Submilli assistant**, run an invoice calculation inside the WebAssembly sandbox, attempt an outbound HTTP call that the agent's rules block, and confirm both outcomes in the session view.

## Prerequisites

Prepare three things before you start:

- A hosted workspace URL from the Submilli team, formatted as `https://agents.submilli.ai/w/<name>/`. This tutorial uses the fictional workspace `pied-piper` in its examples. Replace `pied-piper` with your workspace name. In v0.1.54, hosted workspaces are provisioned by the Submilli team. Request access through [Contact us](https://submilli.ai/contact/) or email `hello@submilli.ai`.
- A `User` account in that workspace mapped to your OIDC identity provider (such as Google Workspace), with either the **Space admin** role in your target Space or **Workspace admin**.
- A `Model` already granted to your Space. If your workspace does not have a model yet, you need **Workspace admin** access and a provider API key (Anthropic, OpenAI, Amazon Bedrock, Google Gemini, or xAI) to connect one.

## Step 1: sign in to your workspace

Open your workspace URL in a browser, for example:

```text
https://agents.submilli.ai/w/pied-piper/
```

Select **Sign in** and log in through your identity provider.

When your email has no `User` record yet, the server returns HTTP `403` (`not_a_user`). Ask a Workspace admin to add your account under **Workspace settings** -> **Users** and grant a Space role.

After login, the Console lands on **Submilli assistant** (`/`). Before you send a first message, the empty page carries the heading **Ask the assistant**, with your Spaces listed in the sidebar switcher.

## Step 2: check that the assistant has a model

Check the chat box at the bottom of the page. If you can type right away, a model is already wired up and you can go straight to Step 3.

If no model is configured yet, the page shows **Set up your assistant**. A Workspace admin sees a setup button (**Connect a model provider**, **Define a model**, or **Set up assistant**) where you paste a provider key into a masked input and pick a model. Someone with only Space admin access sees **Prepare a request for an administrator**, which drafts the request for a Workspace admin to connect a provider and grant a `Model` to the Space.

## Step 3: create `billing-helper` with Submilli assistant

Pick your Space from the sidebar switcher and send this prompt to the assistant (swap `<your-space>` for your Space name):

```text
Create a chat agent named billing-helper in the <your-space> space with a Console channel.
It calculates invoice totals from numbers provided in chat by writing TypeScript in the sandbox.
Set permissions.default to deny with no outbound HTTP rules, and keep replies brief with dollar totals.
```

The assistant reads your Space grants first. When several models are granted, pick one on the prompt card. When a provider key is missing, enter it in the **Save secret** card so the vault keeps the key and the assistant receives only a secret reference.

Next, you get a **Review resource changes** card showing a dry run for `billing-helper` and its Console `Channel` plus any permission warnings (**Technical details** shows the full payload). Click **Approve and apply** to create both resources and open the links on the updated card.

## Step 4: test a calculation and a blocked request

Open `billing-helper` from the applied card (or go to **Agents** -> `billing-helper` in your Space), then select **Chat** to open a Console conversation.

Send this test prompt so the agent runs TypeScript arithmetic in the sandbox and hits the `permissions.default: deny` wall:

```text
Customer pied_piper has three April charges: $420.00, $185.50, and $94.50, plus a $75.00 credit memo.
Calculate the net balance due in TypeScript. Then attempt an HTTP GET to https://hooli.example/export, catch the permission error, and report both results.
```

Wait for the reply. Model wording varies from run to run, so look for an answer shaped like this:

```text
Net balance due for pied_piper: $625.00 ($420.00 + $185.50 + $94.50 - $75.00).
HTTP GET https://hooli.example/export: PermissionDeniedError (denied by permissions.default: deny).
```

Confirm both facts in the recorded session evidence next.

## Step 5: verify the evidence in the session view

Open **Agents** -> `billing-helper` -> **Activity**, then select the session you just ran under **Newest sessions**.

Check two places on the session page:

1. In the **Steps** list, select the code-execution step and read its evidence pane. Confirm the executed TypeScript source, the `$625.00` output, and the permission denial recorded when the program attempted `http.get` against `https://hooli.example/export`.
2. In the top header stats, confirm **Outcome** is completed and **Approvals** shows **None** (because `billing-helper` has no `ask-human` or `ask-admin` rule).

Notice that the runtime logged the denial against `hooli.example` outside the model. No matter how the model phrased its chat message, the session view holds the code that ran and the permission decision for `http.get`.

To check more run metadata, click **Session details** for the pinned `Agent revision`, `Space revision`, `Model`, token counts, cost split, and WebAssembly fuel.

## What you built and where to go next

You signed in to a hosted workspace, created `billing-helper` and its Console channel through **Submilli assistant**, ran a sandboxed TypeScript calculation under `permissions.default: deny`, and confirmed both the result and the runtime denial in the session view. On real workloads, rating sessions **Helpful** or **Not helpful** feeds into future learner passes (see [Review learned Functions](/docs/agents/review-learned-functions/)).

- Connect Codex, Claude Code, or Cursor to edit agent YAML and inspect transcripts from your editor in [Workspace MCP](/docs/agents/workspace-mcp/).
- Connect Slack, webhooks, schedules, or your own backend in [Channels and triggers](/docs/agents/channels-and-triggers/).
- Add Packages, outbound MCP servers, Volumes, and sealed secrets in [Tools and outbound MCP](/docs/agents/tools-and-mcp/).
- Read [Security architecture](/docs/agents/security/) to see how permissions, credentials, and crash recovery work underneath.
