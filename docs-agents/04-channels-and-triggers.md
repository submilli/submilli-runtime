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

An agent starts working when something opens a session for it. People and applications use a channel. A clock, an event or another system uses a trigger.

## Choose an entry point

| Entry point | Who or what starts it | Agent type |
| --- | --- | --- |
| [Console chat](#console-chat-channel) | Signed-in workspace users | Chat |
| [Slack](#slack-socket-mode-channel) | Mentions, threads and direct messages | Chat |
| [Embedded `useChat`](#embedded-usechat-channel) | Users of your own web app | Chat |
| [Embedded Pi](/docs/agents/embedded-pi/) | Your application opens an External Channel session and runs the model loop | External |
| [Schedule](#cron-schedule-trigger) | A cron expression | Autonomous |
| [Webhook](#webhook-triggers-linear-and-google-cloud-pubsub) | Linear or Google Cloud Pub/Sub | Autonomous |
| [API trigger](#call-an-agent-from-your-backend-with-an-api-trigger) | Your backend, a CI job or another agent | Autonomous |

An External Channel can bind one Function per named input. Opening pins a compatible Function. Pi invokes it before inference. Schedules, webhooks and API triggers can run a Function directly. Chat always starts with the agent's model. A Function can come from a reviewed learner proposal or an admin’s own code. See [How agents learn](/docs/agents/learning/). Triggers also start `type: learner` agents.

## Before you start

Make sure you have these pieces in place:

- A Space with an existing valid `Agent` (`type: chat` for chat channels, `type: external` for External Channels, `type: autonomous` for triggers).
- For an External Channel, grant the opener `external_controller` on the named Channel.
- A Space `ServiceAccount` with a `SpaceRoleBinding` granting `user` or `admin`, so Slack channels and triggers can open sessions.
- For API triggers, `trigger_runner` granted to the `User` or `ServiceAccount` that calls `POST /v1/spaces/{space}/triggers/{name}/runs`.
- For immediate schedule runs (**Run now** or `POST .../run`), **Space admin**. `trigger_runner` does not grant this.
- If using Slack, two Space secrets of types `slack_app_token` and `slack_bot_token`. If using webhooks, a global `Webhook` resource granted on `Space.spec.grants.webhooks`.

## Use your coding agent

If your coding agent is connected over [Workspace MCP](/docs/agents/workspace-mcp/) with `resources:apply`, open a prefilled prompt to draft and dry-run a `Channel` or `Trigger` before applying it.

```text agent-prompt
Read https://submilli.ai/docs/agents/channels-and-triggers/ and
https://submilli.ai/docs/agents/reference/resources/ as the source.

Ask me for my target space, existing agent name, service account name, and
which entry point I want to add (Console channel, Slack channel, useChat
channel, External Channel, schedule trigger, webhook trigger, or API trigger).
For an External Channel, read https://submilli.ai/docs/agents/embedded-pi/
and ask for input schemas and the controller identity. Do not invent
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

On Console channels, only a variable literally named `email` is populated automatically by name from verified OIDC sign-in claims. Any other verified identity variable must declare `identity: true` in `spec.variables` (with no `default`, because `identity: true` implies required). Console binds that variable to the verified `<provider>:<subject>` identity string and rejects caller overrides. Ordinary required variables (including one named `identity` without `identity: true`) stay caller-supplied.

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

Key Slack fields:

- `allowed_channels` restricts which Slack channel IDs (`C...` or `G...`) the bot responds in. Leave it empty to allow any channel the bot is invited to.
- `listen_channels` names channels where the bot receives messages even without an `@mention`. If `allowed_channels` is non-empty, listed `listen_channels` IDs must also appear in `allowed_channels`. In listen channels, the agent can decline to reply by calling `no_response`.
- `direct_messages.principal` controls whether DMs run as the `service_account` (default) or as the matched workspace `user`. Set `on_unmatched_user: deny` to refuse DMs from Slack accounts that do not map to a workspace `User`.
- `reactions` maps Slack emoji names (`pass` and `fail`) to session assessments stored for future learner runs.

Slack channels cannot accept ephemeral `session` secrets, so binding an agent that requires a `session` secret marks the Slack channel invalid.

## Embedded `useChat` channel

Use `use_chat` to embed a workspace agent inside your own web application using the Vercel AI SDK `useChat` SSE stream (`x-vercel-ai-ui-message-stream: v1`).

If your backend passes per-user variables such as `customerId`, declare them under `Agent.spec.variables` on a dedicated chat agent (for example `billing-portal`), keeping any agent bound to a Slack channel free of required custom variables so Slack channels stay valid:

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

The response returns `{ "id": "<session-id>", "chat_token": { "token": "sct_...", "expires_at": 1791910800 } }`.

- `expires_at` is a Unix timestamp in seconds. It is present when you set `chat_token_expires_in_hours`. If you leave that unset, it is omitted and the token stays valid until the session closes.
- Pass the `sct_` token to your browser app. The browser then streams messages directly to `POST /v1/sessions/{id}/chat` without your backend credential.
- On that stream, permission approvals arrive as `data-approval` parts, and `submilli:human` questions arrive as `data-question` parts. See [Permissions and approvals](/docs/agents/permissions-and-approvals/#understand-how-approvals-and-questions-are-routed).
- Changes to `allowed_origins` take effect without a server restart.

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

Webhooks use a two-step grant model. First, a Workspace admin creates a global `Webhook` resource and grants it in `Space.spec.grants.webhooks`:

- `linear` verifies deliveries with an HMAC signature backed by a `webhook_signing_secret` `GlobalSecret`.
- `google_pubsub` verifies pushes with a Google-signed RS256 OIDC bearer token (checking issuer, configured audience, expiry, `email_verified`, and `service_account_email`) and verifies that the push envelope's `subscription` field matches `spec.google_pubsub.subscription` (no shared secret).

Read `spec.endpoint_id` from the applied `Webhook` resource (or **Endpoint UUID** on its Console page) to find the receiver URL `{public_url}/v1/webhooks/{endpoint_id}`. The server commits each verified delivery plus matching run requests in one transaction before returning HTTP `200`.

Second, a Space admin binds a `Trigger` to one or more event types on that granted webhook:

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

Webhook deliveries queue by `(space, webhook, concurrency_key)` across subscribing triggers. The source sets `concurrency_key`.

- **Linear** uses the Linear thread or session key.
- **Google Cloud Pub/Sub** uses the first of these values it finds, scoped to the subscription.
  1. The message's non-empty `orderingKey`
  2. The value of the configured `concurrency_key_attribute`
  3. The message's `message_id`. Messages that reach this step do not wait for each other

Like schedule triggers, webhook triggers cannot supply ephemeral `session` secrets.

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

A new run returns `201 Created` and `{"session": "<session-id>"}`. Supply all bound session secrets in `secrets` on the first request. For a retry, use the same caller, `Idempotency-Key`, and inputs. A matching retry returns `200 OK` with the original session ID. See [API-trigger runs](/docs/agents/reference/api/#triggers-and-api-trigger-runs) for validation and replay rules.

Check run status and open explicit questions with `GET /v1/spaces/{space}/triggers/{name}/runs/{session}`:

```sh
curl -sS "https://agents.submilli.ai/w/pied-piper/v1/spaces/pied-piper/triggers/refund-review/runs/<session-id>" \
  -H "Authorization: Bearer $TRIGGER_RUNNER_TOKEN"
```

Check `state` for completion. The `questions` array lists explicit questions only. If the run stays `running` with an empty array, [check for a pending permission approval](/docs/agents/permissions-and-approvals/#understand-how-approvals-and-questions-are-routed).

:::note[API trigger callbacks]
The server accepts `spec.api.callback` but does not deliver callbacks. Poll the run status endpoint to track completion and waits.
:::

## Verify your entry point

Verify that the entry point is valid and actually opens a session:

1. Check resource validity in the Console under **Setup** → **Channels** or **Triggers** (or call `get_resource` over Workspace MCP). Confirm `status.validity.state` is `valid`. If it reports `invalid`, read `status.validity.reason` (common causes are a missing `service_account` session-open role binding, an ungranted webhook, or a `session` secret on a Slack, schedule, or webhook agent).
2. Trigger one live check:
   - For Console chat, open **Agents** → your agent → **Chat** and send a test message.
   - For Slack, inspect `GET /v1/spaces/{space}/channels/{channel}/slack-status` (or the Console channel page) to confirm Socket Mode is connected, then mention the bot in an allowed channel.
   - For embedded `useChat`, open a session with `POST /v1/sessions` and stream a test message to `POST /v1/sessions/{id}/chat` using the returned `sct_` token from an origin listed in `allowed_origins`.
   - For an External Channel, [send a fresh delivery](/docs/agents/embedded-pi/#verify-a-fresh-delivery) and check the entry decision, callback count and outcome.
   - For a schedule trigger, select **Run now** on the agent page (or `POST /v1/spaces/{space}/triggers/{name}/run`, which requires trigger-creation authority held by **Space admin**, not `trigger_runner`) and confirm a new session appears under **Activity** → **Run history**.
   - For a webhook trigger, send a real or test event from Linear or Google Cloud Pub/Sub to `{public_url}/v1/webhooks/{endpoint_id}`, then check `GET /v1/webhooks/{name}/history` (or the Console webhook page) and confirm a session starts under **Activity**.
   - For an API trigger, run the `POST .../runs` and `GET .../runs/{session}` `curl` commands and confirm `state` reaches `succeeded`, pauses with a pending `submilli:human` question in `questions`, or pauses on a permission approval visible in `GET /v1/approvals?space=<space>&status=pending`.

## Next steps

- Attach Packages, outbound MCP servers, Volumes, and secrets in [Packages, outbound MCP, and secrets](/docs/agents/tools-and-mcp/).
- Lock down operations with `default: deny` and approvals in [Permissions and approvals](/docs/agents/permissions-and-approvals/).
- Look up all YAML fields and HTTP routes in [Resources](/docs/agents/reference/resources/) and [HTTP API](/docs/agents/reference/api/).
