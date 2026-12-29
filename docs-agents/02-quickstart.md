---
title: "Agent setup and troubleshooting"
description: "Check your workspace access, fix sign-in problems and find the results of your first run."
slug: agents/quickstart
docType: how-to
product: agents
sidebar:
  label: "Setup and troubleshooting"
  order: 2
---

Already at **Ask the assistant**? [Create your first agent](/docs/agents/first-agent/#1-create-a-billing-agent).

## Prerequisites

You need three things:

- Your workspace link. If your team already uses Agents, ask your Workspace admin. Otherwise, [request a workspace](https://submilli.ai/contact/).
- Access to **Submilli assistant** in `system-assistant`.
- The [Space admin role](/docs/agents/reference/resources/#roles) in a [Space](/docs/agents/reference/concepts/#spaces-and-declarative-yaml) that has a model.

New to Submilli? The free-to-try plan includes 100 trillion CPU operations and requires a credit card up front. To start free without an account, self-host open-source [Submilli Runtime](/docs/runtime/) (Apache-2.0). For a company-wide rollout, see [Enterprise onboarding](#enterprise-onboarding-5000month-minimum).

## Sign in to your workspace

1. Open the `agents.submilli.ai/w/…` link in your invitation.
2. Select **Sign in with Google** or **Sign in with Microsoft** if your workspace offers it.
3. Choose the account whose email matches your invitation. If you have multiple accounts, check the address before you continue.

If you see **Sign in as** in a training workspace, use the training username instead.

## Find the assistant

Open **Submilli assistant**. The name after **Acts in** tells you where the assistant will create your agent. For example, **Acts in Billing** means the new agent will belong to the Billing Space. To change it, select another Space in the sidebar.

When you can type in **Ask the assistant**, [create your first agent](/docs/agents/first-agent/#1-create-a-billing-agent).

If you can’t sign in or type a message, [match your screen to a setup fix](#troubleshoot-setup).

## Troubleshoot setup

| What you see | Fix |
| --- | --- |
| `403 not_a_user` after sign-in | [Check your email and invitation](#sign-in-returns-not_a_user) |
| You can sign in but can’t create an agent | [Check your Space and role](#you-can-sign-in-but-cant-create-an-agent) |
| No workspace link | [Find your workspace](#find-your-workspace) |
| No model or assistant is configured | [Set up your assistant](#set-up-your-assistant) |
| The configuration needs repair | [Restore your assistant](#restore-your-assistant) |
| No chat access | [Get access to your assistant](#get-access-to-your-assistant) |
| You land on Home, Approvals or Agents | [Ask for assistant access](#you-land-on-home-approvals-or-agents) |
| The assistant asks which model to use, or finds none | [Choose a model](#choose-a-model) |
| The assistant asks for a key | [Save it as a secret](#the-assistant-asks-for-a-key) |

After fixing access, return to [create the agent](/docs/agents/first-agent/#1-create-a-billing-agent).

### Sign-in returns not_a_user

First check the workspace link and the email you chose. If your browser picked a different account, open the invitation in a private window and choose the invited address.

If you still see `403 not_a_user`, ask a Workspace admin to check that address under **Workspace settings** → **Users** in this workspace. Once they add or correct it, open the invitation again.

### You can sign in but can’t create an agent

In the sidebar, select the Space your admin set up for you. You may only have **Space user** access in the default Space. If you still can’t create the agent, ask your Workspace admin to confirm **Space admin** and a [granted model](#choose-a-model) in that Space. The **Workspace admin** badge alone doesn’t tell you your Space role.

### Find your workspace

Use the URL in your invitation. For example, a hosted workspace named `pied-piper` opens here.

```text
https://agents.submilli.ai/w/pied-piper/
```

### Set up your assistant

You see this when no model or assistant is configured. A Workspace admin who also has **Space admin** in `system-assistant` can connect a provider, enter its key in the masked field and choose a model. Providers include Anthropic, OpenAI, Amazon Bedrock, Google Gemini and xAI.

If the model exists but you lack the Space admin role during setup, select **Review assistant setup access** to see the role bindings for `system-assistant`.

### Restore your assistant

You see this when the existing configuration needs repair. Ask your Workspace admin to check the model and assistant settings.

### Get access to your assistant

You see this when you don’t have chat access. Select **Prepare a request for an administrator**. A Workspace admin can grant access under **Workspace settings** or through a `SpaceRoleBinding`. Once you have access, reload the Console.

Without chat access you can still create the agent directly under **Agents** → **Create an agent**.

### You land on Home, Approvals or Agents

If you can’t open **Submilli assistant**, ask your Workspace admin for **Assistant user** in `system-assistant`. This grants chat access. You’ll still need **Space admin** in the Space where you create the agent.

### Choose a model

In your Space, open **Granted by the workspace** → **Models**. Send the assistant the model’s **Name** and the name of the Space you selected in the sidebar. The longer **Provider model** identifies the model at the provider and won’t work as the local name.

If the assistant reports no models but you see one, reply with the Space and model name in the same conversation. For example, if the Space is Operations and the Name is `claude-haiku-4-5`, send this.

```text
Use claude-haiku-4-5 in Operations. Keep the existing grants.
Propose just billing-helper and its Console channel for review.
```

If the list is empty, ask your workspace admin to grant a model to that Space. When it appears, [return to the setup prompt](/docs/agents/first-agent/#1-create-a-billing-agent).

### The assistant asks for a key

Choose a model already granted to your Space. If you need to supply a provider key, use **Save secret**. The assistant gets a vault reference. Keep keys out of chat.

## Check the proposed changes

Use the [agent creation prompt](/docs/agents/first-agent/#1-create-a-billing-agent) in the Space you selected. If the proposed permissions differ, ask the assistant to correct them before you approve. If the assistant offers several models, choose one granted to that Space.

<details>
<summary>Why allow one host?</summary>

The rule exposes the HTTP tool so you can test a blocked call. Without any HTTP rule the tool would be unavailable and the program couldn’t try the request. Both example hosts are placeholders.

</details>

<details>
<summary>Read the dry run and resource details</summary>

The sidebar may show **Billing** while the configuration uses its identifier `billing`. Check the selected Space and both proposed resources. In a dry run, `applied` describes what would happen if you approved the change. A proposed `revision: "0"` means the resource must be new. Its first saved revision is `1`. If you see `root.ephemeral`, temporary storage resets after each program.

</details>

## Pause scheduled learning

Approving the Agent and Channel can also create `billing-helper-learner` and a daily schedule. The [Learner](/docs/agents/learning/#learners-and-researchers) reviews completed chats and can propose changes to instructions or code. Its runs use model tokens and can incur charges.

To stop future runs, open **Agents** → **billing-helper** → **Learning** and turn **Learning** off. This pauses the schedule and keeps the configuration and history. You can still chat with `billing-helper`.

## Reopen the chat

To return to the agent after setup, open **Agents** → `billing-helper` → **Chat**. On **New chat**, check the selected agent before choosing **Start chat**.

Send the [balance prompt](/docs/agents/first-agent/#2-check-the-balance). Wait for the reply before trying the [optional permission test](/docs/agents/first-agent/#3-test-the-permission-rule) in the same chat.

## Find the program results

For a quick check, open **Tool calls** in chat. Turn on **Advanced** if the panel is hidden. For the full record, follow these steps.

1. Select **Inspect session**. Under **What happened**, find **Ran a program** for each turn. Messages and replies count as steps too, so use the turn labels.
2. Under **Turn 1**, select **Ran a program**. If the details cover the list, use **Previous** to move past the messages. Check that **Program** subtracts the $75.00 credit from the three charges ($420.00, $185.50 and $94.50).
3. Read the result above **What came out**. The balance is $625.00, which can appear as dollars or as 62500 cents.

If you also sent the [permission test](/docs/agents/first-agent/#3-test-the-permission-rule), find **Ran a program** marked **Refused** in that turn. **Why** shows `PermissionDeniedError` and **Program** shows `hooli.example`. Your rule allows only `status.pied-piper.example`.

| Problem | Fix |
| --- | --- |
| A reply but no program step | Send the [balance prompt](/docs/agents/first-agent/#2-check-the-balance) again. Ask the agent to run the calculation in TypeScript, then check the latest turn |
| No **Refused** step | The agent skipped the call or caught the error. Send the [permission test](/docs/agents/first-agent/#3-test-the-permission-rule) again and check the new program step |
| You closed the chat | Go to **Agents** → `billing-helper` → **Activity** → **Newest sessions**. If the list is empty, select **Look at the last 30 days** and open your conversation |

To confirm which model ran, open **Session details** → **Usage** → **Model**. The suffix in `claude-haiku-4-5@1` means revision 1. This identifies the agent’s model. The Console assistant may use a different model. Ask the admin who configured it in `system-assistant` to confirm.

While chat is open, **Outcome** reads **Not yet**. **Approvals** shows **None** because neither rule asks a person to decide. **Session details** shows the revision, model, tokens and fuel. Cost can read **Not known** if the model has no price.

## Let it learn

Close the chat and rate the result. A Learner can review completed sessions and propose changes when it finds a pattern. A single test does not guarantee a Proposal.

To see repeated work on a schedule, use an **autonomous** agent with a [schedule trigger](/docs/agents/channels-and-triggers/#cron-schedule-trigger). Let it handle several real cases with learning enabled. Check **Learning** → **Proposals** for proposed changes. A Space admin can [review a learned Function](/docs/agents/review-learned-functions/) before it runs. See [How agents learn](/docs/agents/learning/) for what happens during trials.

## Continue the tutorial

Return to [the first agent tutorial](/docs/agents/first-agent/) to finish your checks. To use your own data, [connect a tool](/docs/agents/tools-and-mcp/) and [set its permissions](/docs/agents/permissions-and-approvals/). You can also [review the code an agent proposes for repeat requests](/docs/agents/review-learned-functions/).

## Enterprise onboarding ($5,000/month minimum)

Enterprise has a $5,000/month minimum with no setup fee, metered by compute ([WebAssembly fuel](https://submilli.ai/pricing/)). It adds optional [bring your own cloud (BYOC)](/docs/agents/deploy-byoc/), self-hosted code execution and model-free (deterministic) agents.

1. [Contact Submilli](https://submilli.ai/contact/) and ask for Enterprise. Say whether you want Submilli’s cloud, the default, or your own cloud account.
2. Agree on terms. See [pricing](https://submilli.ai/pricing/).
3. For Submilli’s cloud, you get a workspace link like `https://agents.submilli.ai/w/<workspace>/`. For BYOC, follow [Deploy Submilli Agents in your cloud](/docs/agents/deploy-byoc/), including container image access.
4. Your first Workspace admin [signs in](#sign-in-to-your-workspace) and adds your team under **Workspace settings** → **Users**.
