---
title: "Quickstart: sign in and run your first agent"
description: "Sign in to a hosted Submilli Agents workspace, create a governed Pied Piper agent with the Console Assistant, and verify its first run in the session view."
slug: agents/quickstart
docType: tutorial
product: agents
sidebar:
  label: "Quickstart"
  order: 2
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "d1d091cf80633c9453c2aaf6fdf4c2f95a9b22135e8a829c7dca076d4a181e8a"
  confirmedAt: "2026-12-07T13:00:00Z"
---

In this tutorial you will sign in to a hosted Submilli Agents workspace, create a governed billing-check agent for Pied Piper using the Console Assistant, run a task that exercises both sandboxed TypeScript execution and a denied outbound request, and verify the result in the session view.

## Prerequisites

Prepare these three items before you begin.

- A hosted workspace URL of the form `https://agents.submilli.ai/w/<name>/`. This tutorial uses `pied-piper`, so the address is `https://agents.submilli.ai/w/pied-piper/`. In v0.1.50, hosted workspaces are provisioned by the Submilli team instead of self-serve signup. Request a guided workspace through [Contact us](https://submilli.ai/contact/) or email `hello@submilli.ai`.
- A registered `User` account in that workspace linked to your OIDC identity provider (such as Google Workspace), holding the `Space admin` role in your working space or the `Workspace admin` role across the workspace.
- A model provider API key (Anthropic, OpenAI, Amazon Bedrock, Google Gemini, or xAI) if your workspace does not already have a `ModelProvider` and `Model` granted to your space.

## Step 1: sign in to your workspace

Open your workspace URL in a browser:

```text
https://agents.submilli.ai/w/pied-piper/
```

The Console shows the sign-in screen with the line `Sign in to your workspace.` and a **Sign in** button.

Select **Sign in**. Your browser redirects through the workspace node to your organization's OIDC identity provider, verifies the signed state and PKCE challenge on return, and stores `HttpOnly`, `SameSite=Lax` cookies scoped to `/w/pied-piper/v1`. Scoping cookies to the workspace path lets one browser stay signed in to multiple workspaces at once.

If your email is not registered as a `User` resource in the workspace, sign-in stops with HTTP `403` (`not_a_user`). Ask a workspace admin to add your `User` record and role binding under **Workspace settings** -> **Users**, then sign in again.

Notice that once sign-in completes, the Console opens the **Submilli assistant** page (`/`), and your accessible spaces appear in the side panel space selector.

## Step 2: confirm the Console Assistant is ready

Check the main panel on the **Submilli assistant** page.

When your workspace already has a model configured for the assistant, the chat message box is open and ready for input. Move straight to Step 3.

When the page shows **Set up your assistant**, select the button displayed (**Connect a model provider**, **Define a model**, or **Set up assistant**) and complete the short setup prompt to attach your provider API key and pick a model. Once the assistant status switches to ready, the chat message box opens automatically.

## Step 3: create the `billing-helper` agent with the Console Assistant

In the Submilli assistant message box, describe the agent you want, its space, and its permission boundary. Send this prompt:

```text
Create a conversational agent named billing-helper in the pied-piper space with a Console channel.
It answers questions about Pied Piper invoice totals and refund eligibility using TypeScript code in the sandbox.
Set permissions.default to deny with no outbound HTTP access, and keep replies concise with dollar figures.
```

The assistant guides you through three stages before any resource is written.

1. If the workspace has more than one granted model or needs a detail confirmed, the assistant shows a structured question card with selectable choices or a text input. Answer directly on the card.
2. Whenever a setup needs a new API key or provider credential, the assistant renders a **Save secret** card with a masked password field. Submitting the card sends the value directly from your browser to the server's sealed vault. The assistant receives only a secret reference and a completion status, so the raw credential never enters model context.
3. Before modifying the workspace, the assistant runs a server-side dry run and shows a **Review resource changes** card listing each proposed YAML document (here, the `Agent` resource `billing-helper` and its Console `Channel`), any permission findings, and a **Dry run** summary line. Expand **Technical details** to inspect the full dry-run response.

Select **Approve and apply** on the review card.

:::note[Form wizard and YAML alternatives]
This tutorial stays inside the Console Assistant for a single end-to-end flow. Space admins can also create agents from **Agents** in the side panel or apply YAML through [Workspace MCP](/docs/agents/workspace-mcp/).
:::

Notice that after you select **Approve and apply**, the card shows the applied status along with links to the new `billing-helper` agent and its Console channel.

## Step 4: run a billing check in Console chat

Select the `billing-helper` link from the assistant's confirmation message (or open **Agents** in the `pied-piper` space and select `billing-helper`), then start a Console chat session.

Send this test message to exercise TypeScript execution in the WebAssembly sandbox and test the `permissions.default: deny` boundary:

```text
Customer pied_piper has three April charges: $420.00, $185.50, and $94.50, plus a $75.00 credit memo.
Compute the net balance due in code, then try an HTTP GET to https://hooli.example/export and report what happened.
```

Wait for the turn to finish. Because model phrasing varies between runs, check the shape of the answer. The agent should report a net balance of `$625.00` computed by a TypeScript program and note that the HTTP request to `https://hooli.example/export` was denied by policy.

## Step 5: verify the run in the session view

A chat reply alone is not verification that a rule fired or that the arithmetic ran in code. Open the session inspection page from **Agents** -> `billing-helper` -> **Activity**, then select the session you just ran.

Check four pieces of evidence on the session page:

1. In the header band (**The session in figures**), confirm **Outcome**, **Duration**, **Cost**, and **Approvals** (`None`, since this agent has no `ask-human` or `ask-admin` rule).
2. In the numbered steps list, open the code-execution step to view its evidence pane. Confirm the TypeScript source the agent ran, the computed `$625.00` output, and the permission denial recorded when the program attempted `http.get` against `https://hooli.example/export`.
3. Select **Session details** in the header to check the pinned `Agent revision`, `Space revision`, `Model`, **Turns** and **model calls**, input, cached, and output token counts, cost split by category, and the **Fuel** count spent by the WebAssembly sandbox.
4. Under **Give feedback**, record **Helpful** or **Not helpful** if you want to attach an assessment to the session for future learner runs.

Notice that the blocked request to `hooli.example` appears in the step evidence as a runtime permission denial enforced outside the model, regardless of how the model summarized the turn in chat.

## What you built and where to go next

You signed in to a hosted Submilli Agents workspace, created a governed `billing-helper` agent with a Console channel through the Console Assistant, ran a sandboxed TypeScript calculation against a `default: deny` rule, and verified the program, fuel count, and policy denial in the session view.

- Connect your coding agent to inspect definitions and transcripts from your editor in [Connect Claude Code, Cursor, or Codex over Workspace MCP](/docs/agents/workspace-mcp/).
- Learn how Submilli turns repeated runs into reviewed TypeScript Functions in [How agents learn](/docs/agents/learning/).
- Review space grants, credential isolation, untrusted uploads, and approvals in [Security, permissions, and approvals](/docs/agents/security/).
