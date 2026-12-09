---
title: "Channels and triggers"
description: "Expose Submilli Agents through Console chat, Slack Socket Mode, embedded useChat, cron schedules, webhooks, and HTTP API triggers."
slug: agents/channels-and-triggers
docType: how-to
product: agents
sidebar:
  label: "Channels and triggers"
  order: 4
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "7c8e9bbc601b19265122d08c05ec76c38ce54b675e22695c334a9a1dfb50d98d"
  confirmedAt: "2026-12-07T22:37:04.923Z"
---

An agent sits idle until an entry point opens a session for it. Attach a `Channel` (Console chat, Slack, or an embedded `useChat` app) when people talk back and forth with a `type: chat` agent. Attach a `Trigger` (cron schedule, webhook, or HTTP API) when an external event or clock starts a fresh run on a `type: autonomous` or `type: learner` agent.

Make sure you have these pieces in place first:

- A Space with an existing valid `Agent` (`type: chat` for channels, `type: autonomous` for triggers).
- A Space `ServiceAccount` with a `SpaceRoleBinding` granting `user` (or `admin`) so Slack channels and triggers can open sessions. For API triggers, grant `trigger_runner` to the caller (`User` or `ServiceAccount`) that starts runs over HTTP.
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

Console channels populate the agent's `identity` and `email` variables from verified OIDC sign-in claims and reject caller overrides. Users need **Console user**, **Space user**, or **Space admin** in the Space to open sessions on the channel.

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

```yaml
apiVersion: agents.submilli.ai/v1
kind: Channel
metadata:
  space: pied-piper
  name: portal-chat
spec:
  use_chat:
    agent: billing-helper
    allowed_origins:
      - https://app.pied-piper.example
```

Your backend opens each session with a workspace principal (such as a `ServiceAccount` Bearer token `sma_...`) by calling `POST /v1/sessions`, passing trusted `variables` (like `customerId` from your own auth layer) and any required `secrets`:

```sh
curl -sS -X POST "https://agents.submilli.ai/w/pied-piper/v1/sessions" \
  -H "Authorization: Bearer $SUBMILLI_TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "space": "pied-piper",
    "channel": "portal-chat",
    "variables": { "customerId": "pied_piper" }
  }'
```

The response returns `{ "id": "<session-id>", "chat_token": { "token": "sct_...", "expires_at": ... } }`. Pass that short-lived `sct_` token to your browser app so the browser streams messages directly to `POST /v1/sessions/{id}/chat` without exposing your backend credential. Changes to `allowed_origins` take effect live on the CORS layer without restarting the node.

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

Webhooks use a two-step grant model. First, a workspace admin creates a global `Webhook` resource (`linear` with a `webhook_signing_secret` `GlobalSecret`, or `google_pubsub` with a Pub/Sub subscription and service account email) and grants it in `Space.spec.grants.webhooks`. Read `status.endpoint_id` from the applied `Webhook` resource (or its Console page) to find the verified receiver URL `{public_url}/v1/webhooks/{endpoint_id}`. The node commits each verified delivery plus matching run requests in one transaction before returning HTTP `200`.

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

Webhook deliveries queue by `(space, webhook, concurrency_key)` across subscribing triggers, where `concurrency_key` is a Linear thread or session key, or the configured Pub/Sub `concurrency_key_attribute`. Like schedule triggers, webhook triggers cannot supply ephemeral `session` secrets.

## Call an agent from your backend with an API trigger

An API trigger lets an external service, CI job, or another agent harness invoke a workflow defined in Submilli Agents over HTTP. You declare expected input names under `spec.api.inputs` and reference them inside `spec.run.prompt` or `spec.permissions` filters.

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

A new run comes back with `201 Created` and `{"session": "<session-id>"}`. Retrying with the same caller, `Idempotency-Key`, and inputs returns `200 OK` with that same session ID. Pass any ephemeral `session` secrets the agent expects inside `"secrets": { "NAME": "value" }` in the JSON body. Missing or unexpected inputs get HTTP `400`.

Check run status and open questions with `GET /v1/spaces/{space}/triggers/{name}/runs/{session}`:

```sh
curl -sS "https://agents.submilli.ai/w/pied-piper/v1/spaces/pied-piper/triggers/refund-review/runs/<session-id>" \
  -H "Authorization: Bearer $TRIGGER_RUNNER_TOKEN"
```

The JSON payload gives `state` (`running`, `succeeded` with `result`, `inconclusive` with `answer`, `failed` with `reason`, or `cancelled`) and a `questions` array when the run is paused. For `to: "human"` items on runs your backend started, post decisions to `POST /v1/approvals/{id}/decision`. `ask-admin` items wait on a human approver in the Console **Approvals** queue.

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
   - For a schedule trigger, select **Run now** on the agent page (or `POST /v1/spaces/{space}/triggers/{name}/run`) and confirm a new session appears under **Activity** -> **Run history**.
   - For a webhook trigger, send a real or test event from Linear or Google Cloud Pub/Sub to `{public_url}/v1/webhooks/{endpoint_id}`, then check `GET /v1/webhooks/{name}/history` (or the Console webhook page) and confirm a session starts under **Activity**.
   - For an API trigger, run the `POST .../runs` and `GET .../runs/{session}` `curl` commands and confirm `state` reaches `succeeded` (or pauses on a visible pending item in `questions`).

## Next steps

- Attach Packages, outbound MCP servers, Volumes, and secrets in [Tools and outbound MCP](/docs/agents/tools-and-mcp/).
- Lock down operations with `default: deny` and approvals in [Permissions and approvals](/docs/agents/permissions-and-approvals/).
- Look up all YAML fields and HTTP routes in [Resources](/docs/agents/reference/resources/) and [HTTP API](/docs/agents/reference/api/).
