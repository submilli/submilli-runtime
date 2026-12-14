---
title: "Channels and triggers"
description: "Expose Submilli Agents through Console chat, Slack Socket Mode, embedded useChat, cron schedules, webhooks, and HTTP API triggers."
slug: agents/channels-and-triggers
docType: how-to
product: agents
sidebar:
  label: "Channels and triggers"
  order: 4
---

An agent sits idle until an entry point opens a session for it. Attach a `Channel` (Console chat, Slack, or an embedded `useChat` app) when people talk back and forth with a `type: chat` agent. Attach a `Trigger` (cron schedule, webhook, or HTTP API) when an external event or clock starts a fresh run on a `type: autonomous` or `type: learner` agent.

Make sure you have these pieces in place first:

- A Space with an existing valid `Agent` (`type: chat` for channels, `type: autonomous` for triggers).
- A Space `ServiceAccount` with a `SpaceRoleBinding` granting `user` (or `admin`) so Slack channels and triggers can open sessions. For API triggers, grant `trigger_runner` to the caller (`User` or `ServiceAccount`) that calls `POST /v1/spaces/{space}/triggers/{name}/runs`. Immediate schedule runs (**Run now** / `POST .../run`) require trigger-creation authority (**Space admin**), which `trigger_runner` does not grant.
- If using Slack, two Space secrets of types `slack_app_token` and `slack_bot_token`. If using webhooks, a global `Webhook` resource granted on `Space.spec.grants.webhooks`.

## Use your coding agent

If your coding agent is connected over [Workspace MCP](/docs/agents/workspace-mcp/) with `resources:apply`, open a prefilled prompt to draft and dry-run a `Channel` or `Trigger` before applying it.

```text agent-prompt
Read https://submilli.ai/docs/agents/channels-and-triggers/ and
https://submilli.ai/docs/agents/reference/resources/ as the source.

Ask me for my target space, existing agent name, service account name, and
which entry point I want to add (Console channel, Slack channel, useChat
channel, schedule trigger, webhook trigger, or API trigger). Do not invent
names or ask me to paste secret tokens.

Use describe_resource_kind for Channel or Trigger, draft the YAML document for
agents.submilli.ai/v1, and run dry_run_resources first. Show me the dry-run
outcomes and ask for my confirmation before calling apply_resources. After
applying, report the active revision and validity status.
```

After the resource applies, run [Verify your entry point](#verify-your-entry-point).

## Console chat channel

A Console channel lets signed-in workspace users chat with an agent directly in the web Console, upload files, paste images, and take over a live cloud browser tab when the agent uses a browser Package.

```yaml
apiVersion: agents.submilli.ai/v1
kind: Channel
metadata:
  space: pied-piper
  name: billing-console
spec:
  console:
    agent: billing-helper
    instructions: Help Pied Piper staff check customer invoices and credits.
```

On Console channels, only a variable literally named `email` is populated automatically by name from verified OIDC sign-in claims. Any other verified identity variable must declare `identity: true` in `spec.variables` (with no `default`, because `identity: true` implies required); Console binds that variable to the verified `<provider>:<subject>` identity string and rejects caller overrides. Ordinary required variables (including one named `identity` without `identity: true`) stay caller-supplied.

```yaml title="Agent (fragment)"
spec:
  variables:
    userId:
      identity: true
```

Resolve customer ownership from that verified identity inside a trusted Package rather than trusting a caller-supplied customer ID. Users need **Console user**, **Space user**, or **Space admin** in the Space to open sessions on the channel.

## Slack Socket Mode channel

Slack channels connect outbound over Socket Mode, so your workspace does not need a public inbound Slack webhook URL. One `Channel` document can serve channel mentions and threads under `channels`, direct messages under `direct_messages`, or both.

```yaml
apiVersion: agents.submilli.ai/v1
kind: Channel
metadata:
  space: pied-piper
  name: billing-slack
spec:
  slack:
    enabled: true
    service_account: slack-runner
    app_token: slack-app-token
    bot_token: slack-bot-token
    reactions:
      pass: ["+1", "white_check_mark"]
      fail: ["-1"]
    channels:
      agent: billing-helper
      instructions: Answer billing questions in the thread and stay concise.
      allowed_channels: [C0PIEDPIPER]
      listen_channels: [C0PIEDPIPER]
    direct_messages:
      agent: billing-helper
      instructions: Help the requester privately with account lookups.
      principal: user
      on_unmatched_user: deny
      allowed_users: []
```

Key Slack fields in `v0.1.54`:

- `allowed_channels` restricts which Slack channel IDs (`C...` or `G...`) the bot responds in. Leave it empty to allow any channel the bot is invited to.
- `listen_channels` names channels where the bot receives messages even without an `@mention`. If `allowed_channels` is non-empty, listed `listen_channels` IDs must also appear in `allowed_channels`. In listen channels, the agent can decline to reply by calling `no_response`.
- `direct_messages.principal` controls whether DMs run as the `service_account` (default) or as the matched workspace `user`. Set `on_unmatched_user: deny` to refuse DMs from Slack accounts that do not map to a workspace `User`.
- `reactions` maps Slack emoji names (`pass` and `fail`) to session assessments stored for future learner runs.

Slack channels cannot accept ephemeral `session` secrets, so binding an agent that requires a `session` secret marks the Slack channel invalid.

## Embedded `useChat` channel

Use `use_chat` to embed a workspace agent inside your own web application using the Vercel AI SDK `useChat` SSE stream (`x-vercel-ai-ui-message-stream: v1`).

If your backend passes per-user variables such as `customerId`, declare them under `Agent.spec.variables` on the target chat agent first (for example on a dedicated `billing-portal` agent, keeping `billing-helper` free of required custom variables so Slack channels stay valid):

```yaml title="Agent (fragment)"
spec:
  variables:
    customerId: { required: true }
```

```yaml
apiVersion: agents.submilli.ai/v1
kind: Channel
metadata:
  space: pied-piper
  name: portal-chat
spec:
  use_chat:
    agent: billing-portal
    allowed_origins:
      - https://app.pied-piper.example
```

Your backend opens each session with a workspace principal (such as a `ServiceAccount` Bearer token `sma_...`) by calling `POST /v1/sessions`, passing trusted `variables` from your own auth layer, `chat_token_expires_in_hours` for a bounded browser token lifetime, and any bound `session` secrets:

```sh
curl -sS -X POST "https://agents.submilli.ai/w/pied-piper/v1/sessions" \
  -H "Authorization: Bearer $SUBMILLI_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "space": "pied-piper",
    "channel": "portal-chat",
    "variables": { "customerId": "pied_piper" },
    "chat_token_expires_in_hours": 1
  }'
```

The response returns `{ "id": "<session-id>", "chat_token": { "token": "sct_...", "expires_at": 1791910800 } }`. `expires_at` is an optional Unix timestamp in seconds: it is present when `chat_token_expires_in_hours` is set, and omitted when you leave `chat_token_expires_in_hours` unset (in which case the token stays valid until the session closes). Pass the `sct_` token to your browser app so the browser streams messages directly to `POST /v1/sessions/{id}/chat` without exposing your backend credential. On that SSE stream, permission approvals arrive as `data-approval` parts and explicit `submilli:human` questions arrive as `data-question` parts (see [Permissions and approvals](/docs/agents/permissions-and-approvals/#understand-how-approvals-and-questions-are-routed)). Changes to `allowed_origins` take effect live on the CORS layer without restarting the node.

## Cron schedule trigger

Schedule triggers start a fresh autonomous run on a 5-field or 6-field cron expression. Each scheduled tick commits once alongside its session so restarts never double-fire a recorded tick.

```yaml
apiVersion: agents.submilli.ai/v1
kind: Trigger
metadata:
  space: pied-piper
  name: morning-billing-scan
spec:
  service_account: billing-runner
  schedule:
    cron: "0 8 * * 1-5"
    time_zone: America/Los_Angeles
    missed: once
    concurrency: forbid
  run:
    agent: billing-scanner
    prompt: Scan Pied Piper invoices for ${tick.date} and report anomalies.
    variables:
      customerId: pied_piper
```

Set `missed` to `skip`, `once` (default), or `all` to control catch-up after downtime, and set `concurrency` to `forbid` (default) or `allow`. Add `run.function` when an approved Function should handle matching ticks before calling the agent's model. See [How agents learn](/docs/agents/learning/) for how bound Functions execute.

## Webhook triggers (Linear and Google Cloud Pub/Sub)

Webhooks use a two-step grant model. First, a workspace admin creates a global `Webhook` resource and grants it in `Space.spec.grants.webhooks`:

- `linear` verifies deliveries with an HMAC signature backed by a `webhook_signing_secret` `GlobalSecret`.
- `google_pubsub` verifies pushes with a Google-signed RS256 OIDC bearer token (checking issuer, configured audience, expiry, `email_verified`, and `service_account_email`) and verifies that the push envelope's `subscription` field matches `spec.google_pubsub.subscription` (no shared secret).

Read `spec.endpoint_id` from the applied `Webhook` resource (or **Endpoint UUID** on its Console page) to find the receiver URL `{public_url}/v1/webhooks/{endpoint_id}`. The node commits each verified delivery plus matching run requests in one transaction before returning HTTP `200`.

Second, a space admin binds a `Trigger` to one or more event types on that granted webhook:

```yaml
apiVersion: agents.submilli.ai/v1
kind: Trigger
metadata:
  space: pied-piper
  name: linear-billing-triage
spec:
  service_account: billing-runner
  instructions: Update the Linear issue with your findings and link the invoice ID.
  webhook:
    name: linear
    events:
      - type: AgentSessionEvent
  run:
    agent: billing-triage
    prompt: Inspect the incoming Linear event, gather account context, and post next steps.
```

Webhook deliveries queue by `(space, webhook, concurrency_key)` across subscribing triggers. For Linear, `concurrency_key` comes from the Linear thread or session key. For Google Cloud Pub/Sub, `concurrency_key` follows a three-step precedence scoped to the subscription: (1) the message's non-empty `orderingKey`, else (2) the value of the configured `concurrency_key_attribute`, else (3) the message's `message_id` (so messages with neither an ordering key nor the configured attribute do not serialize against each other). Like schedule triggers, webhook triggers cannot supply ephemeral `session` secrets.

## Call an agent from your backend with an API trigger

An API trigger lets an external service, CI job, or another agent harness invoke a workflow defined in Submilli Agents over HTTP. Every name listed in `spec.api.inputs` must be declared under `Agent.spec.variables` on the target autonomous agent. Inputs are named strings, and callers must pass every listed input (and no unlisted names) on each start.

Declare matching variables (and any optional ephemeral `session` secrets) on the autonomous `Agent`:

```yaml title="Agent (fragment)"
apiVersion: agents.submilli.ai/v1
kind: Agent
metadata:
  space: pied-piper
  name: refund-reviewer
spec:
  type: autonomous
  model: claude-sonnet
  variables:
    customerId: { required: true }
    invoiceId: { required: true }
  # Optional: bind a session secret if each API call supplies a short-lived token.
  # secrets:
  #   CALLER_TOKEN: { secret: caller-session-token }
```

Then attach the API `Trigger` to that agent:

```yaml
apiVersion: agents.submilli.ai/v1
kind: Trigger
metadata:
  space: pied-piper
  name: refund-review
spec:
  service_account: billing-runner
  api:
    inputs: [customerId, invoiceId]
    concurrency: allow
  run:
    agent: refund-reviewer
    prompt: Review refund eligibility for customer ${vars.customerId} on invoice ${vars.invoiceId}.
```

Start a run by sending `POST /v1/spaces/{space}/triggers/{name}/runs` with a principal that holds the `trigger_runner` role (even a **Space admin** needs `trigger_runner` bound to call this endpoint) and a required `Idempotency-Key` header:

```sh
curl -sS -X POST "https://agents.submilli.ai/w/pied-piper/v1/spaces/pied-piper/triggers/refund-review/runs" \
  -H "Authorization: Bearer $TRIGGER_RUNNER_TOKEN" \
  -H "Idempotency-Key: refund-pied-piper-inv-4021" \
  -H "Content-Type: application/json" \
  -d '{
    "variables": {
      "customerId": "pied_piper",
      "invoiceId": "inv-4021"
    }
  }'
```

A new run comes back with `201 Created` and `{"session": "<session-id>"}`. Secret names in the request body are validated first (malformed secret names fail before replay lookup); after validation, retrying with the same caller, `Idempotency-Key`, and inputs returns `200 OK` with that original session ID before sealing or processing any replacement `secrets` in the retry body. If the agent binds any ephemeral `session` secrets, the initial caller must supply every bound secret name inside `"secrets": { "NAME": "value" }` in the JSON body; if the agent binds none, omit `"secrets"` (unbound secret names are rejected). Missing or unexpected inputs or session secrets on a new run return HTTP `400`.

Check run status and open explicit questions with `GET /v1/spaces/{space}/triggers/{name}/runs/{session}`:

```sh
curl -sS "https://agents.submilli.ai/w/pied-piper/v1/spaces/pied-piper/triggers/refund-review/runs/<session-id>" \
  -H "Authorization: Bearer $TRIGGER_RUNNER_TOKEN"
```

The REST JSON payload gives `state` (`running`, `succeeded` with `result`, `inconclusive` with `answer`, `failed` with `reason`, or `cancelled`) and a `questions` array containing pending explicit `submilli:human` questions only. (Over Workspace MCP, `get_api_run_status` returns `state` plus a `pending_questions` integer count instead of a `questions` array.) Permission approval requests (`ask-human` and `ask-admin`) are not included in `questions`, and a run paused on a permission rule still reports `state: "running"` with an empty `questions` array. To find and decide pending permission approvals for a run, list `GET /v1/approvals?space=<space>&status=pending` (which returns up to 100 rows per page by default; follow `next_cursor` until null), match items where `session` equals `<session-id>` (permission approval items include `rule` and omit `questions`; question items include `questions` and omit `rule`), check `can_decide`, and post decisions to `POST /v1/approvals/{id}/decision`. `ask-admin` items wait on a human approver in the Console **Approvals** queue. See [Permissions and approvals](/docs/agents/permissions-and-approvals/#understand-how-approvals-and-questions-are-routed) for the full routing matrix.

:::note[API trigger callbacks in v0.1.54]
`spec.api.callback` (`url` and `signing_secret`) is accepted and validated in `v0.1.54` YAML schemas, but outbound signed callback delivery is not yet wired. Poll `GET /v1/spaces/{space}/triggers/{name}/runs/{session}` to track completion and waits.
:::

## Verify your entry point

Verify that the entry point is valid and actually opens a session:

1. Check resource validity in the Console under **Setup** -> **Channels** or **Triggers** (or call `get_resource` over Workspace MCP). Confirm `status.validity.state` is `valid`. If it reports `invalid`, read `status.validity.reason` (common causes are a missing `service_account` session-open role binding, an ungranted webhook, or a `session` secret on a Slack, schedule, or webhook agent).
2. Trigger one live check:
   - For Console chat, open **Agents** -> your agent -> **Chat** and send a test message.
   - For Slack, inspect `GET /v1/spaces/{space}/channels/{channel}/slack-status` (or the Console channel page) to confirm Socket Mode is connected, then mention the bot in an allowed channel.
   - For embedded `useChat`, open a session with `POST /v1/sessions` and stream a test message to `POST /v1/sessions/{id}/chat` using the returned `sct_` token from an origin listed in `allowed_origins`.
   - For a schedule trigger, select **Run now** on the agent page (or `POST /v1/spaces/{space}/triggers/{name}/run`, which requires trigger-creation authority held by **Space admin**, not `trigger_runner`) and confirm a new session appears under **Activity** -> **Run history**.
   - For a webhook trigger, send a real or test event from Linear or Google Cloud Pub/Sub to `{public_url}/v1/webhooks/{endpoint_id}`, then check `GET /v1/webhooks/{name}/history` (or the Console webhook page) and confirm a session starts under **Activity**.
   - For an API trigger, run the `POST .../runs` and `GET .../runs/{session}` `curl` commands and confirm `state` reaches `succeeded`, pauses with a pending `submilli:human` question in `questions`, or pauses on a permission approval visible in `GET /v1/approvals?space=<space>&status=pending`.

## Next steps

- Attach Packages, outbound MCP servers, Volumes, and secrets in [Tools and outbound MCP](/docs/agents/tools-and-mcp/).
- Lock down operations with `default: deny` and approvals in [Permissions and approvals](/docs/agents/permissions-and-approvals/).
- Look up all YAML fields and HTTP routes in [Resources](/docs/agents/reference/resources/) and [HTTP API](/docs/agents/reference/api/).
