---
title: "Permissions and approvals"
description: "Write default-deny permission rules, add ask-human and ask-admin gates, handle upload-triggered approvals and masked questions, and decide requests in Console or Slack."
slug: agents/permissions-and-approvals
docType: how-to
product: agents
sidebar:
  label: "Permissions and approvals"
  order: 6
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "4a232854108c8ecfecee360fa23cb415098995485d10e5c41558c4f8dbc1a562"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

A model can ignore prompt instructions when untrusted input arrives. Put hard limits in `spec.permissions` instead, so the runtime checks each operation outside the model and stops sensitive calls until a person approves.

You need two things before editing rules:

- **Space admin** access to edit your `Agent` resource.
- At least one user bound to **Approver**, **Space admin**, or **Workspace admin** if you plan to use `ask-admin` or trigger approvals.

## Use your coding agent

If your coding agent is connected over [Workspace MCP](/docs/agents/workspace-mcp/) with `resources:apply`, use this prompt to inspect Capabilities and dry-run permission rules first.

```text agent-prompt
Read https://submilli.ai/docs/agents/permissions-and-approvals/ and
https://submilli.ai/docs/agents/reference/resources/ as the source.

Ask me for my space name, agent name, and which operations should be allowed,
denied, or gated with ask-human or ask-admin. Do not invent names or widen
permissions beyond what I request.

Call get_resource for the Agent and list_capabilities for the space and its
Packages so each Capability name and filter field is verified. Draft the
updated spec.permissions block with default: deny, run dry_run_resources, and
show me any permission_findings before asking to call apply_resources.
```

After applying your rules, complete [Verify rules and approval handling](#verify-rules-and-approval-handling).

## Write per-caller default-deny rules

Each `Agent` carries `spec.permissions`, compiled into the same semantic policy engine used by [Submilli Runtime Blueprints](/docs/runtime/reference/permissions/). Rules are grouped by caller (`main` for model-generated TypeScript, plus one optional list per attached Package) and evaluated in order from top to bottom. The first matching rule decides the call (`allow`, `deny`, `ask-human`, or `ask-admin`). Unmatched calls fall through to `permissions.default` (`deny` or `allow`).

This Pied Piper billing agent lets `main` read charges for the active customer, asks the chat participant before issuing refunds up to `$500`, asks a Space approver for larger refunds, and denies all other calls:

```yaml
apiVersion: agents.submilli.ai/v1
kind: Agent
metadata:
  space: pied-piper
  name: refund-assistant
spec:
  model: claude-sonnet
  instructions: Process Pied Piper customer billing inquiries and refund requests.
  variables:
    customerId: { required: true }
  packages:
    - "@pied-piper/billing"
  secrets:
    BILLING_API_KEY: { secret: billing-api-key }
  permissions:
    default: deny
    main:
      - name: allow-customer-charges
        capability: pied-piper.com/charges.list
        filter: 'customerId == ${vars.customerId}'
        action: allow
      - name: ask-human-small-refund
        capability: pied-piper.com/refunds.create
        filter: 'customerId == ${vars.customerId} and amountCents <= 50000'
        action: ask-human
      - name: ask-admin-large-refund
        capability: pied-piper.com/refunds.create
        filter: 'customerId == ${vars.customerId} and amountCents > 50000'
        action: ask-admin
    "@pied-piper/billing":
      - capability: http.get
        filter: 'host == "billing.pied-piper.example"'
        action: allow
      - capability: http.post
        filter: 'host == "billing.pied-piper.example"'
        action: allow
      - capability: secrets.get
        filter: 'name == "BILLING_API_KEY"'
        action: allow
  execution:
    approval_timeout: 2h
  root:
    ephemeral: { size: 1Gi }
```

Filter expressions support `==`, `!=`, `<`, `<=`, `>`, `>=`, `glob`, `matches`, `contains`, boolean combinators `and`, `or`, `not`, parentheses, and `${vars.NAME}` substitution (any referenced variable must appear in `spec.variables`). See the [Runtime filter language reference](/docs/runtime/reference/filter-language/) for the complete grammar.

Set `spec.execution.approval_timeout` to override the node's default 24-hour (`86400s`) wait deadline. Waiting on a person does not consume the program's `max_duration` budget, and restarting the server preserves the original deadline without extending it.

## Understand how approvals are routed

Where a pending prompt lands depends on the rule action and how the session started:

| Session origin | `ask-human` | `ask-admin` |
| --- | --- | --- |
| Console chat | Inline card in the conversation (and **Approvals**) | Console **Approvals** queue (human **Approver**, **Space admin**, or **Workspace admin**) |
| Slack channel or DM | Inline Block Kit card in the Slack thread (`Approve` / `Deny`, 100,000-byte detail cap) | Console **Approvals** queue |
| Embedded `useChat` | Streamed `data-approval` event answered with the session's `sct_` chat token | Console **Approvals** queue |
| Schedule or webhook trigger | Console **Approvals** queue | Console **Approvals** queue |
| API trigger | Console **Approvals** queue, or decided via `POST /v1/approvals/{id}/decision` by the `trigger_runner` that started the run | Console **Approvals** queue (human approvers only) |

Service accounts cannot decide admin queue approvals. Each approval authorizes one specific call once. Repeating the same call asks again, while replaying a crashed turn reuses the recorded decision. If the person denies the request or the timeout expires, the runtime throws a catchable `PermissionDeniedError` inside the program.

## Handle upload-triggered approval escalation

When a user attaches a file or pastes an inline image in chat, the runtime treats that session as holding untrusted content. Even if your agent's rules allow outbound writes, the runtime automatically escalates allowed calls to these Capabilities into `ask-human` (labeled `session-holds-files`) for both `main` and attached Packages:

- `http.post`, `http.put`, `http.patch`, `http.delete`, and `http.request`
- `git.push` (refused outright because Git workers cannot suspend for consent)
- WebSocket exchanges (`ws.exchange`), enabled space tools (`tools.call`), sub-agent runs (`agent.run`), and any outbound `mcp.*` call

Explicit `deny` rules stay denied. You do not need to write extra rules to enable this guard, and reviewers will see `session-holds-files` noted on the approval card.

## Ask structured or masked questions with `submilli:human`

Programs can also pause to ask a person for missing details using `ask` from `submilli:human` (`human.ask` is allowed for `main` by default even under `permissions.default: deny`). Calls are synchronous, like all Submilli standard-library functions:

```ts
import { ask } from "submilli:human";

function main(): string {
  const reply = ask(
    {
      text: "Choose which credit memo to apply to pied_piper.",
      answer: "choice",
      choices: [
        { value: "cm-101", label: "April overage ($75.00)" },
        { value: "cm-102", label: "SLA credit ($120.00)" },
      ],
    },
    { to: "human", timeout: "30m" },
  );
  return reply.answer === "choice" ? reply.selected.join(",") : "";
}
```

When the person declines, the timeout runs out, or the channel cannot show the prompt, `ask` throws `NoAnswerError` with `reason` set to `"declined"`, `"expired"`, or `"unanswerable"`.

For one-time passcodes or temporary credentials, Package code (never `main`) can set `answer: "text"` with `sensitive: true` and no `initial` value:

```ts
import { ask } from "submilli:human";

export function requestVerificationCode(): string {
  const reply = ask({
    text: "Enter the 6-digit verification code from your authenticator app.",
    answer: "text",
    sensitive: true,
    maxLength: 16,
  });
  return reply.answer === "text" ? reply.text : "";
}
```

Masked questions work differently from ordinary prompts:

- `main` cannot set `sensitive: true`. Only Packages can ask for masked secrets.
- Console chat and **Approvals** show a masked input box that collapses to `••••` after submission, and ordinary chat replies cannot answer the prompt. Slack ignores thread replies and collects the secret in a private Block Kit modal via **Answer** so it never lands in channel history.
- The server seals the value under a per-session data key, leaves it out of transcripts, call logs, and API responses, and deletes it once the step finishes or the run closes.

## Review and decide requests in Console or Slack

Pending approvals sit under **Work** -> **Approvals** in your Space, ordered in **Waiting on you** by soonest deadline.

You do not need to read raw JSON to decide a request. Each card names the action in plain text, shows the agent's reason and arguments, and links straight to the run via **Open session**. Open **Technical details** to check the Capability, caller, rule name, filter, and raw payload.

Approving or answering resumes the paused program. Denying or declining (with an optional note) throws `PermissionDeniedError` for a permission rule or `NoAnswerError` for a `submilli:human` question. Past decisions stay searchable under **Earlier approvals** by status (`Approved`, `Answered`, `Denied`, `Expired`, `Cancelled`).

In Slack, respond straight on the thread's Block Kit card with **Approve** / **Deny** or **Answer** / **Decline**.

## Verify rules and approval handling

Test your rules before putting real customer traffic on them:

1. Open a Console chat on `refund-assistant` with `customerId` set to `pied_piper`.
2. In one message, ask the agent to list `pied_piper` charges, issue a `$50.00` refund (`amountCents: 5000`), and list `hooli` charges.
3. Watch the three outcomes. Listing `pied_piper` runs right away, the `$50.00` refund stops on an inline **Approve** / **Deny** card, and the `hooli` lookup fails under `permissions.default: deny`.
4. Decide the refund card, then open **Agents** -> `refund-assistant` -> **Activity**, click the session, and check both the **Approvals** count in the header and each recorded check in **Steps**.

## Next steps

- Read [Security architecture](/docs/agents/security/) for the full enforcement boundary, vault cryptography, and upload scanning pipeline.
- Look up the approval REST endpoints (`/v1/approvals`, `/v1/approvals/{id}/decision`, `/v1/sessions/{id}/approvals`) in the [HTTP API reference](/docs/agents/reference/api/).
- Review how learned Functions inherit these same rules in [Review learned Functions](/docs/agents/review-learned-functions/).
