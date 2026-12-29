# @submilli/slack-bot

A Slack Web API client for bot-owned messages, conversations, users, direct
messages, and reactions. Inbound events and OAuth installation remain the
responsibility of the surrounding service.

## Blueprint and harness setup

```yaml
packages:
  - "@submilli/slack-bot"

secrets:
  SLACK_BOT_TOKEN:
    harness:
      required: true
```

Bind the bot OAuth token as `SLACK_BOT_TOKEN` when creating the harness
session. The package reads it through `submilli:secrets`; no `auth_proxy` rule
is needed.

Run `submilli blueprint add-package @submilli/slack-bot` to add the package and
scaffold its permissions. Review the generated `slack.com/bot/*` grants and
allow only the operations the program needs. The namespace already identifies
the bot context, so capability payloads contain only fields operators can
meaningfully filter: conversation and user identifiers, page sizes, and time
bounds.

Give the Slack app only the bot-token scopes required by those operations.
Typical scopes include conversation read/history scopes, `users:read`,
`chat:write`, `reactions:write`, `im:write`, and `mpim:write`. The bot must be a
member of private conversations and generally must join channels it reads or
writes.

## Read limits

Permission rules can limit each read using these request fields.

| Operation | Fields |
| --- | --- |
| `listMessages` | `channelId`, `limit`, `cursor`, `oldest`, `latest` |
| `getThread` | `channelId`, `threadTs`, `limit`, `cursor` |
| `getMessage` | `channelId`, `ts`, `threadTs` |
| `listMembers` | `channelId`, `limit`, `cursor` |
| `listConversations`, `listUsers` | `limit`, `cursor` |

- `limit` is the page size the package sends. It is `null` when the call
  omits it, and Slack then picks its own page size. A `limit` that is not a
  whole number of at least 1 throws `SlackError` with code `invalid_limit`
  before the check, because Slack reads `0` as "no limit" on some methods.
- `cursor` is `null` on a first page, including an empty cursor, and the
  continuation cursor otherwise.
- `oldest`, `latest`, `ts`, and `threadTs` are Slack timestamps as numbers of
  seconds, so `oldest >= 1767225600` compares times. They are `null` when
  omitted. Slack writes timestamps such as `1767225600.000100`: up to ten
  digits, then up to six decimals. Anything else throws `SlackError` with code
  `invalid_ts` before the check.
- `threadTs` on `getThread` names the thread. Slack accepts any message in
  the thread there and returns the whole thread, so it does not bound which
  replies come back.

An omitted `limit` is `null`. It matches `limit == null` and fails
`limit <= 50`. It also matches `not (limit > 50)`, so use the positive
comparison to require an explicit page size.

The first matching rule decides. Use `default: deny` and replace any broader
grants for the same operations, including generated grants. Otherwise another
rule can still allow a request with a missing or excessive `limit`.

Rules that check only `channelId`, or have no filter, keep their outcomes
for valid inputs. See `tests/policy/existing-rules.ts`. A rule limits one
request at a time. It cannot cap the total across pages or calls.

Here `main` can request up to 50 messages per page in one channel. History
requests must start on or after 1 January 2026. Thread requests are limited
to the first page.

```yaml
default: deny
permissions:
  main:
    - capability: slack.com/bot/listMessages
      filter: channelId == "C0123456789" and limit <= 50 and oldest >= 1767225600
      action: allow
    - capability: slack.com/bot/getThread
      filter: channelId == "C0123456789" and limit <= 50 and cursor == null
      action: allow
```

## Message blocks

`sendMessage` accepts optional `blocks: Record<string, unknown>[]` for Slack
Block Kit messages. `text` remains required as fallback text for notifications
and accessibility. Blocks pass through unchanged; Slack validates their contents.
Absent or empty arrays omit the `blocks` field. More than 50 blocks throws
`SlackError` with code `invalid_blocks` before a request is sent.

```ts
import slack from "@submilli/slack-bot";

slack.sendMessage({
    channelId: "C0123456789",
    text: "Deploy finished.",
    blocks: [
        { type: "header", text: { type: "plain_text", text: "Deploy finished" } },
        { type: "section", text: { type: "mrkdwn", text: "All 214 checks green." } },
    ],
});
```

## Message metadata

New posts can carry Slack message metadata from the session variable
`SLACK_BOT_MESSAGE_METADATA`. The package reads it through `submilli:variables`.
`submilli blueprint add-package` scaffolds `variables.get` for that name.
Existing blueprints must add the grant too: without it, every new post fails
with `PermissionDeniedError`, even when the variable is unset. When the grant
is present and the variable is unset, posts omit metadata and match the
previous request.

The value is JSON in Slack's generic shape, and nothing else:

```json
{"event_type":"task_created","event_payload":{"id":"11223","title":"Redesign Homepage"}}
```

`event_type` is a non-empty string of letters, digits, underscores, and hyphens.
`event_payload` is a JSON object. The package does not interpret the payload.
An empty or differently shaped value throws `SlackError` with code
`invalid_metadata` before any Slack request. `updateMessage` does not send
metadata, so Slack keeps whatever is already stored on the message.

```yaml
variables:
  SLACK_BOT_MESSAGE_METADATA: {}

permissions:
  '@submilli/slack-bot':
    - capability: variables.get
      filter: name == "SLACK_BOT_MESSAGE_METADATA"
      action: allow
```

## Development

Run:

```bash
submilli build test -p @submilli/slack-bot
```

Put `SLACK_BOT_TOKEN` in `.env` to enable live read tests.
`SLACK_TEST_CHANNEL` enables the message-lifecycle test in an approved channel.
`SLACK_TEST_DM_USER_ID` enables the 1:1 DM test, and the comma-separated
`SLACK_TEST_GROUP_DM_USER_IDS` enables the group-DM test.

## Policy tests

The scripts in `tests/policy/` run as a real `main` caller under restricted
blueprints of the same name, without a token or network:

- `user-ids.ts` shows that a blocked user ID is denied alone and inside a
  list, and that one argument holding a comma, a space, or a line break is
  rejected with `invalid_user_id` before the check.
- `metadata-malformed.ts` shows that a malformed `SLACK_BOT_MESSAGE_METADATA`
  is rejected on every send path, including a thread reply, before a token is
  read, and that `updateMessage` still reaches `secrets.get`.
- `metadata-valid.ts` and `metadata-absent.ts` show that a valid value and an
  unset variable both reach `secrets.get` on every send path.
- `metadata-denied.ts` shows that a missing `variables.get` grant denies every
  send path even when the variable is set, and that `updateMessage` does not
  read it.
- `read-limits.ts` shows rules that cap page size, allow only a first page,
  and bound a time window, and that an omitted `limit` or bound is denied by
  them.
- `existing-rules.ts` shows that rules naming only `channelId`, or no field,
  allow and deny the same calls whatever the new fields hold.

`cargo test -p submilli --test package_policy` runs them.
