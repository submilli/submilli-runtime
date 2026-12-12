---
title: "Permissions and approvals"
description: "Write default-deny permission rules, add ask-human and ask-admin gates, handle upload-triggered approvals and masked questions, and decide requests in Console or Slack."
slug: agents/permissions-and-approvals
docType: how-to
product: agents
sidebar:
  label: "Permissions and approvals"
  order: 6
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

For `main`, the runtime also inserts generated session grants around your explicit rules: Memory grants (with fallback denies) and enabled agent/learner tools are prepended before your `main` rules, while pinned Skills (`skill.load`), human questions (`human.ask`), and session attachment reads (`/attachments`) are appended after your `main` rules so an earlier `deny` rule can block them. Attached top-level Packages remain importable under `default: deny`, while each gated operation enforces its `check()` call against those ordered rules. See [Tools and outbound MCP](/docs/agents/tools-and-mcp/) for the full evaluation order.

This fictional sandbox test assumes you already have the `billing-api-key` Space `Secret` (from [Tools and outbound MCP](/docs/agents/tools-and-mcp/#wire-sealed-secrets-oauth-and-auth_proxy)), a mock `@pied-piper/billing` Package granted to `pied-piper`, and a Console `Channel` bound to `refund-assistant`. It lets `main` read charges and run step-up verification for a supplied `customerId`, asks the chat participant before issuing refunds up to `$500`, asks a Space approver for larger refunds, grants `@pied-piper/billing` only the HTTP, secret, and sensitive `human.ask` capabilities its code needs, and denies all other calls:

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
      - name: allow-step-up-verify
        capability: pied-piper.com/step-up.verify
        filter: 'accountId == ${vars.customerId}'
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
      - capability: human.ask
        filter: 'to == "human" and answer == "text" and sensitive == true and count == 1'
        action: allow
  execution:
    approval_timeout: 2h
  root:
    ephemeral: { size: 1Gi }
```

:::caution[Do not rely on an unverified input variable for customer isolation]
In the sandbox example above, `customerId` is an ordinary required variable supplied when opening a test chat. A filter like `customerId == ${vars.customerId}` checks only that the tool call matches that session variable; it does not prove the caller owns that customer account. In production, derive customer scope from verified identity:

- For Console chat, only a variable literally named `email` is populated automatically by name from verified OIDC claims. Any other verified identity variable must declare `identity: true` in `spec.variables` (with no `default`, because `identity: true` implies required); an ordinary variable named `identity: { required: true }` without `identity: true` stays caller-supplied. Console binds an `identity: true` variable to the verified OIDC `<provider>:<subject>` string and rejects caller overrides:

```yaml title="Agent (fragment)"
spec:
  variables:
    userId:
      identity: true
```

  Pass that verified variable into a trusted Package (or read it in a filter) and resolve customer ownership inside trusted Package code against your directory or billing system.
- For embedded `useChat` and API triggers, inject `customerId` strictly from your own authenticated backend server state, never from untrusted client parameters.
:::

Filter expressions support `==`, `!=`, `<`, `<=`, `>`, `>=`, `glob`, `matches`, `contains`, boolean combinators `and`, `or`, `not`, parentheses, and `${vars.NAME}` substitution (any referenced variable must appear in `spec.variables`). See the [Runtime filter language reference](/docs/runtime/reference/filter-language/) for the complete grammar.

Set `spec.execution.approval_timeout` to override the node's default 24-hour (`86400s`) wait deadline. Waiting on a person does not consume the program's `max_duration` budget, and restarting the server preserves the original deadline without extending it.

## Understand how approvals and questions are routed

Permission approval requests (`ask-human` / `ask-admin`) and explicit `submilli:human` questions (`to: "human"` / `to: "admin"`) share the same decision endpoint, yet several client surfaces expose them through different fields and events.

### Permission approvals (`ask-human` and `ask-admin`)

| Session origin | Rule action | Where it appears | Authorized responder |
| --- | --- | --- | --- |
| Console chat | `ask-human` | Inline approval card in chat (and **Approvals**) | Session opener (while they can still open sessions or use Console chat in the Space) |
| Console chat | `ask-admin` | Console **Approvals** queue | Human **Approver**, **Space admin**, or **Workspace admin** |
| Slack channel or DM | `ask-human` | Inline Block Kit card in the Slack thread (`Approve` / `Deny`, 100,000-byte detail cap) | Slack thread participant (or session opener) |
| Slack channel or DM | `ask-admin` | Console **Approvals** queue | Human **Approver**, **Space admin**, or **Workspace admin** |
| Embedded `useChat` | `ask-human` | Streamed `data-approval` event (and `GET /v1/sessions/{id}/approvals`) | Caller holding the session's `sct_` token (or session opener principal) |
| Embedded `useChat` | `ask-admin` | Console **Approvals** queue | Human **Approver**, **Space admin**, or **Workspace admin** |
| Schedule or webhook trigger | `ask-human` or `ask-admin` | Console **Approvals** queue | Human **Approver**, **Space admin**, or **Workspace admin** |
| API trigger | `ask-human` | Console **Approvals** queue and `GET /v1/approvals` (not in API run `questions`) | Human **Approver**, **Space admin**, or **Workspace admin**, OR the initiating `trigger_runner` principal (including a `ServiceAccount`) while it still holds `triggers: run` |
| API trigger | `ask-admin` | Console **Approvals** queue and `GET /v1/approvals` (not in API run `questions`) | Human **Approver**, **Space admin**, or **Workspace admin** only |

### Explicit questions (`submilli:human` `ask()`)

| Session origin | Question target | Where it appears | Authorized responder |
| --- | --- | --- | --- |
| Console chat | `to: "human"` | Inline question prompt in chat (and **Approvals**) | Session opener |
| Slack channel or DM | `to: "human"` | Inline Block Kit prompt or private modal for `sensitive: true` | Slack thread participant (or session opener) |
| Embedded `useChat` | `to: "human"` | Streamed `data-question` event (and `GET /v1/sessions/{id}/approvals`) | Caller holding the session's `sct_` token (or session opener principal) |
| API trigger | `to: "human"` | `questions` array on `GET /v1/spaces/{space}/triggers/{name}/runs/{session}` (and **Approvals** / `GET /v1/approvals`) | Human **Approver**, **Space admin**, or **Workspace admin**, OR the initiating `trigger_runner` principal while it still holds `triggers: run` |
| Any origin | `to: "admin"` | Console **Approvals** queue (and `questions` for API trigger runs, though only admins/approvers can decide) | Human **Approver**, **Space admin**, or **Workspace admin** |

:::caution[API trigger `questions` omits permission approvals]
On REST, `GET /v1/spaces/{space}/triggers/{name}/runs/{session}` returns `state` plus a `questions` array of pending `submilli:human` questions only; over Workspace MCP, `get_api_run_status` returns `state` plus a `pending_questions` integer count (not a `questions` array). Neither includes `ask-human` or `ask-admin` permission approvals, and a run paused on a permission rule still reports `state: "running"` with `questions: []` (or `pending_questions: 0`).
:::

To handle permission approvals programmatically for an API trigger run (or any Space workflow):

1. List pending items with `GET /v1/approvals?space=<space>&status=pending`. The queue defaults to 100 rows per page (`limit` up to 500), so follow `next_cursor` until null when scanning active Spaces.
2. Match rows to the run by `item.session == <session_id>`. Serialized permission approval items include `rule` and omit `questions` when empty; serialized question items include `questions` and omit `rule` when absent.
3. Check `can_decide` on each item (or `can_decide_in_chat` on items returned by `GET /v1/sessions/{id}/approvals` for embedded chat callers).
4. Submit a decision to `POST /v1/approvals/{id}/decision` (or `POST /v1/sessions/{session}/approvals/{id}/decision` for chat sessions) with `{"decision": "approve"}` or `{"decision": "deny", "reason": "..."}` for permission approvals, or `{"decision": "answer", "answers": [...]}` / `{"decision": "deny"}` for questions.

Service accounts cannot decide `ask-admin` approvals or queue items from schedules and webhooks. The one service-account exception is an API trigger's initiating `ServiceAccount`, which can decide `ask-human` (`to: "human"`) items for runs it started while it still holds `trigger_runner`. Each approval authorizes one specific call once. Repeating the same call asks again, while replaying a crashed turn reuses the recorded decision. If the responder denies the request or the timeout expires, the runtime throws a catchable `PermissionDeniedError` inside the program.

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

For one-time passcodes or temporary credentials, Package code (never `main`) can set `answer: "text"` with `sensitive: true` and no `initial` value. Because the implicit `human.ask` grant applies only to `main`, the `Agent` must grant the Package its own narrowly scoped `human.ask` rule (as shown under `"@pied-piper/billing"` in `refund-assistant` above). Inside the exported Package function:

1. Declare `@capability` in the JSDoc comment and call `check(...)` from `submilli:security` directly in the function body before asking or calling the external API, so the caller (`main`) is authorized for `accountId`.
2. Pass the verification payload as the second argument (`body`) to `post(url, body, headers)` and put `Authorization` in a `Map<string, string>` as the third argument (`headers`), so credential-header masking protects the bearer key and it never lands in the JSON body.
3. Return only a sanitized status object so the secret code never leaks back to `main` or the model.

```ts
import { ask } from "submilli:human";
import { post } from "submilli:http";
import { check } from "submilli:security";
import secrets from "submilli:secrets";

const STEP_UP_URL = "https://billing.pied-piper.example/v1/step-up/verify";

export interface VerificationResult {
  verified: boolean;
  status: number;
}

/**
 * Ask the user for a one-time code and verify it against the billing API.
 * @param accountId The customer account identifier.
 * @returns The sanitized verification result.
 * @capability pied-piper.com/step-up.verify { accountId: string }
 */
export function verifyAccountStepUp(accountId: string): VerificationResult {
  const id = accountId.trim();
  check("pied-piper.com/step-up.verify", { accountId: id });

  const reply = ask(
    {
      text: "Enter the 6-digit verification code from your authenticator app.",
      answer: "text",
      sensitive: true,
      maxLength: 16,
    },
    { to: "human" },
  );
  if (reply.answer !== "text") {
    return { verified: false, status: 400 };
  }

  const apiKey = secrets.get("BILLING_API_KEY");
  if (apiKey === undefined) {
    throw new Error("BILLING_API_KEY is not configured");
  }
  const headers = new Map<string, string>();
  headers.set("Authorization", "Bearer " + apiKey);
  headers.set("Content-Type", "application/json");

  const response = post(
    STEP_UP_URL,
    JSON.stringify({ accountId: id, code: reply.text }),
    headers,
  );
  return { verified: response.status === 200, status: response.status };
}
```

Test the compiled Package against a mock endpoint before publishing to confirm that `Authorization` is sent as a masked HTTP header, only `{ accountId, code }` appears in the request body, and no sensitive value appears in the transcript or response.

Masked questions work differently from ordinary prompts:

- `main` cannot set `sensitive: true`. Only Packages can ask for masked secrets, and Package code should use the unsealed answer directly instead of returning it to `main`.
- Console chat and **Approvals** show a masked input box that collapses to `••••` after submission, and ordinary chat replies cannot answer the prompt. Slack ignores thread replies and collects the secret in a private Block Kit modal via **Answer** so it never lands in channel history.
- **Vault envelope, digest, trace, and erasure:** The workspace vault (`SingleKeyVault`, `XChaCha20-Poly1305`) seals the sensitive answer envelope bound to the approval ID. Separately, a subkey derived from the per-session data key computes a keyed digest stored in SQL (`approval_questions.answer_digest`), leaving `answer_text` null and omitting plaintext from transcripts, call logs, and API responses. Structured approval `tracing` logs emit only state transition metadata (`approval_id`, `session_id`, `status`, `event`), never the plaintext or digest. Once the paused execution step records (or the session closes), the server erases the sealed envelope, leaving only the non-reversible digest in SQL.

## Review and decide requests in Console or Slack

Pending approvals sit under **Work** -> **Approvals** in your Space, ordered in **Waiting on you** by soonest deadline.

You do not need to read raw JSON to decide a request. Each card names the action in plain text and shows the agent's reason and arguments. When your account also has transcript-read access for that session, the card includes an **Open session** link; a standalone **Approver** without transcript access can decide the card without seeing the full transcript. Open **Technical details** to check the Capability, caller, rule name, filter, and raw payload.

Approving or answering resumes the paused program. Denying or declining (with an optional note) throws `PermissionDeniedError` for a permission rule or `NoAnswerError` for a `submilli:human` question. Past decisions stay searchable under **Earlier approvals** by status (`Approved`, `Answered`, `Denied`, `Expired`, `Cancelled`).

In Slack, respond straight on the thread's Block Kit card with **Approve** / **Deny** or **Answer** / **Decline**.

## Verify rules and approval handling

Test your rules in a sandbox Space before putting real customer traffic on them. Make sure you have the `billing-api-key` Space `Secret`, a mock `@pied-piper/billing` Package granted to the Space, and a Console `Channel` bound to `refund-assistant`:

1. Open a Console chat on `refund-assistant` and supply the test variable `customerId` set to `pied_piper`.
2. In one message, ask the agent to list `pied_piper` charges, issue a `$50.00` refund (`amountCents: 5000`), and attempt to list `hooli` charges without catching the error.
3. Watch the three outcomes. Listing `pied_piper` runs right away, the `$50.00` refund stops on an inline **Approve** / **Deny** card, and the `hooli` lookup fails with `PermissionDeniedError` under `permissions.default: deny`.
4. Decide the refund card, then open **Agents** -> `refund-assistant` -> **Activity**, click the session, and check the **Approvals** header count, the recorded approval card in **Steps**, and each executed **Program** alongside its **What came out** return or error output. (Console **Steps** records programs, step outputs or errors, and approval decisions rather than a separate per-call allow/deny log.)

## Next steps

- Read [Security architecture](/docs/agents/security/) for the full enforcement boundary, vault cryptography, and upload scanning pipeline.
- Look up the approval REST endpoints (`/v1/approvals`, `/v1/approvals/{id}/decision`, `/v1/sessions/{id}/approvals`) in the [HTTP API reference](/docs/agents/reference/api/).
- Review how learned Functions inherit these same rules in [Review learned Functions](/docs/agents/review-learned-functions/).
