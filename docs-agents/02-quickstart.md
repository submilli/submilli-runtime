---
title: "Quickstart: sign in and run your first agent"
description: "Sign in to a hosted Submilli Agents workspace, create a Pied Piper billing-check agent with the Submilli assistant, and verify a calculation and a blocked HTTP call in the session view."
slug: agents/quickstart
docType: tutorial
product: agents
sidebar:
  label: "Quickstart"
  order: 2
---

Create a billing agent, check an invoice total in the sandbox, and see the runtime block an HTTP request to a host outside your rules.

## Prerequisites

- A hosted workspace URL. [Request one from Submilli](https://submilli.ai/contact/). Replace `pied-piper` in the examples with your workspace name.
- A registered account with the [Space admin role](/docs/agents/reference/resources/#roles) in your target Space.
- Console chat access in the built-in `system-assistant` Space.
- A model configured for the assistant and a model granted to your target Space.

## Step 1: sign in to your workspace

Open your workspace URL in a browser, for example:

```text
https://agents.submilli.ai/w/pied-piper/
```

Select **Sign in** and log in through your identity provider.

After sign-in, **Submilli assistant** opens with **Ask the assistant** and a Space switcher in the sidebar.

## Step 2: check that the assistant has a model

Check that you can type in the chat box at the bottom of **Submilli assistant**. If you cannot open chat or sign in, see [Troubleshooting sign-in](#troubleshooting-sign-in).

## Step 3: create `billing-helper` with Submilli assistant

Pick your Space from the sidebar switcher and send this prompt to the assistant (swap `<your-space>` for your Space name):

```text
Create a chat agent named billing-helper in the <your-space> space
with a Console channel.
It calculates invoice totals from numbers provided in chat by writing
TypeScript in the sandbox.
Set permissions.default to deny, allow http.get only for
host == "status.pied-piper.example", and keep replies brief with dollar totals.
```

The one allowed host makes `submilli:http` available to the compiler so you can test a runtime denial on another host.

The assistant reads your Space grants first. When several models are granted, pick one on the prompt card. When a provider key is missing, enter it in the **Save secret** card so the vault keeps the key and the assistant receives only a secret reference.

Next, you get a **Review resource changes** card showing a dry run for `billing-helper` and its Console `Channel` plus any permission warnings (**Technical details** shows the full payload). Click **Approve and apply** to create both resources and open the links on the updated card.

## Step 4: test a calculation and a blocked request

Open `billing-helper` from the applied card (or go to **Agents** -> `billing-helper` in your Space), then select **Chat** to open a Console conversation.

Run two separate turns so the calculation and the permission denial each produce their own step in the session record.

First, verify sandboxed TypeScript arithmetic:

```text
Customer pied_piper has three April charges: $420.00, $185.50, and $94.50,
plus a $75.00 credit memo.
Calculate the net balance due in TypeScript and report the dollar total.
```

Wait for the reply and confirm the net balance is `$625.00` (`$420.00 + $185.50 + $94.50 - $75.00`).

Second, ask the agent to call a host outside its allow rule without catching the error, so the runtime denial surfaces directly in the recorded step result:

```text
Now run TypeScript that calls http.get("https://hooli.example/export")
without catching the error, so the runtime denial surfaces in the step
output, and tell me what happened.
```

Model wording varies from run to run, so expect a reply shaped like:

```text
The program failed with PermissionDeniedError when calling
http.get("https://hooli.example/export") because permissions.default is deny.
```

Confirm both steps in the recorded session evidence next.

## Step 5: verify the evidence in the session view

Open **Agents** -> `billing-helper` -> **Activity**, then select the session you just ran under **Newest sessions**.

Check three things on the session page:

1. In the **Steps** list, select the first code-execution step and confirm the executed **Program** TypeScript source and **What came out** showing `$625.00`.
2. Select the step that calls `http.get("https://hooli.example/export")`. Check **What came out** for `PermissionDeniedError`. If the program caught the error, the step shows the returned value instead. Repeat the request without a catch block.
3. In the top header stats, confirm **Outcome** reads **Not yet** (an open Console chat session stays **Not yet** until it closes) and **Approvals** shows **None** (because `billing-helper` has no `ask-human` or `ask-admin` rule).

No matter how the model phrased its chat message, the session view holds the exact program that ran and the uncaught runtime `PermissionDeniedError` returned to the turn.

To check more run metadata, click **Session details** for the pinned `Agent revision`, `Space revision`, `Model`, token counts, cost split, and WebAssembly fuel.

## Let it learn

Close the chat and rate the result. A learner can review completed sessions and propose changes when it finds a pattern. A single test does not guarantee a Proposal.

To see repeated work on a schedule, use an **autonomous** agent with a [schedule trigger](/docs/agents/channels-and-triggers/#cron-schedule-trigger). Let it handle several real cases with learning enabled. Check **Learning** -> **Proposals** for proposed changes. A Space admin can [review a learned Function](/docs/agents/review-learned-functions/) before it runs. See [How agents learn](/docs/agents/learning/) for what happens during trials.

## Troubleshooting sign-in

| What you see | What to do |
| --- | --- |
| HTTP `403` (`not_a_user`) | Ask a Workspace admin to add your account under **Workspace settings** -> **Users** and grant your Space role. |
| Space **Home**, **Approvals**, or **Agents** instead of chat | Ask for Console chat access in `system-assistant`. A Space admin can also create the agent directly under **Agents** -> **Create an agent**. |
| **Get access to your assistant** | Select **Prepare a request for an administrator**. A Workspace admin can grant themselves access in `system-assistant` under **Workspace settings**, then reload the workspace. |
| **Set up your assistant** or **Restore your assistant** | A Workspace admin with **Space admin** in `system-assistant` can connect a provider and choose a model. If you see **Review assistant setup access**, use it to check the role binding. |
