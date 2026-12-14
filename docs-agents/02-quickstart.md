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

## Prerequisites

You need four things before starting:

- A hosted workspace URL provisioned by Submilli, such as `https://agents.submilli.ai/w/<name>/`. Examples below use `pied-piper`; swap in your workspace name. Need one? Reach out via [Contact us](https://submilli.ai/contact/) or `hello@submilli.ai`.
- A `User` record mapped to your OIDC identity with **Space admin** in your target Space (a Workspace admin who also holds Space admin there works too) so you can add `Agent` and `Channel` resources.
- Console chat access in the built-in `system-assistant` Space (granted by a Console role such as **Assistant user**, **Console user**, **Space user**, or **Space admin** in `system-assistant`) so `/` opens **Submilli assistant**. Accounts without that access and without Space creation rights redirect straight to Space **Home**, **Approvals**, or **Agents** instead; if you hold Space creation rights (for example as a Workspace admin) without `system-assistant` chat access, `/` stays on the assistant setup or access screen rather than opening chat. Either way, any Space admin in your target Space can still create `billing-helper` directly from **Agents** -> **Create an agent**.
- A `Model` granted to your target Space and configured on the assistant. If nobody has set up the assistant yet, a Workspace admin with **Space admin** in `system-assistant` and a model provider key (Anthropic, OpenAI, Amazon Bedrock, Google Gemini, or xAI) can finish setup in Step 2.

## Step 1: sign in to your workspace

Open your workspace URL in a browser, for example:

```text
https://agents.submilli.ai/w/pied-piper/
```

Select **Sign in** and log in through your identity provider.

When your email has no `User` record yet, the server returns HTTP `403` (`not_a_user`). Ask a Workspace admin to add your account under **Workspace settings** -> **Users** and grant a Space role.

With Console chat access to `system-assistant`, login lands on **Submilli assistant** (`/`), showing **Ask the assistant** before your first message and your Spaces in the sidebar switcher. Without `system-assistant` chat access (and without Space creation rights), the Console redirects to your Space **Home**, **Approvals**, or **Agents** page instead of showing a lockout screen. A Workspace admin who has Space creation rights but no `system-assistant` chat role stays on `/`, where `/v1/assistant/status` returns `forbidden` before checking assistant configuration so they can grant themselves `system-assistant` access first.

## Step 2: check that the assistant has a model

Check the chat box at the bottom of **Submilli assistant**. If you can type right away, the assistant is ready and you can go straight to Step 3.

If the assistant is not ready for your account yet, `/` displays one of three states: **Set up your assistant** (you have `system-assistant` access, and no model or assistant config exists yet), **Restore your assistant** (configuration needs repair), or **Get access to your assistant** (`/v1/assistant/status` returned `forbidden` because your account lacks Console chat permission in `system-assistant`, checked before configuration state):

- A Workspace admin who already holds **Space admin** in `system-assistant` sees **Connect a model provider**, **Define a model**, **Set up assistant**, or **Choose a model for the assistant**. Paste a provider key into the masked input and choose a model.
- In the `unconfigured` state, a user who has `system-assistant` chat access and a defined `Model` but lacks **Space admin** in `system-assistant` sees **Review assistant setup access** to open the `system-assistant` `SpaceRoleBinding` view.
- In the `forbidden` state (lacking `system-assistant` chat access), `/` shows **Prepare a request for an administrator**; a Workspace admin without `system-assistant` chat access should grant themselves a role in `system-assistant` via **Workspace settings** (or `SpaceRoleBinding` YAML) and reload `/` to continue setup.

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

Allowing `http.get` on one controlled host (`status.pied-piper.example`) makes the runtime compile the `submilli:http` module into the sandbox while `permissions.default: deny` blocks every other host at runtime. Without at least one potentially grantable `http.*` rule, the compiler hides `submilli:http` completely and an HTTP call fails at compile time before reaching the runtime permission check.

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
2. Select the second code-execution step and confirm the executed **Program** calling `http.get("https://hooli.example/export")` alongside the error output in **What came out** showing `PermissionDeniedError` raised by the runtime outside the model. (If a program catches `PermissionDeniedError` and returns a normal value, **Steps** records that returned value instead; Console **Steps** displays executed code, step return or error outputs, and approval cards rather than a separate per-call allow/deny log.)
3. In the top header stats, confirm **Outcome** reads **Not yet** (an open Console chat session stays **Not yet** until it closes) and **Approvals** shows **None** (because `billing-helper` has no `ask-human` or `ask-admin` rule).

No matter how the model phrased its chat message, the session view holds the exact program that ran and the uncaught runtime `PermissionDeniedError` returned to the turn.

To check more run metadata, click **Session details** for the pinned `Agent revision`, `Space revision`, `Model`, token counts, cost split, and WebAssembly fuel.

## What you built and where to go next

You signed in to a hosted workspace, created `billing-helper` and its Console channel through **Submilli assistant**, verified a `$625.00` sandboxed TypeScript calculation, triggered a live `http.get` permission denial against a prohibited host under `permissions.default: deny`, and inspected both steps in the session view. On real workloads, rating sessions **Helpful** or **Not helpful** feeds into future learner passes (see [Review learned Functions](/docs/agents/review-learned-functions/)).

- Connect Codex, Claude Code, or Cursor to edit agent YAML and inspect transcripts from your coding agent in [Workspace MCP](/docs/agents/workspace-mcp/).
- Connect Slack, webhooks, schedules, or your own backend in [Channels and triggers](/docs/agents/channels-and-triggers/).
- Add Packages, outbound MCP servers, Volumes, and sealed secrets in [Tools and outbound MCP](/docs/agents/tools-and-mcp/).
- Read [Security architecture](/docs/agents/security/) to see how permissions, credentials, and crash recovery work underneath.
