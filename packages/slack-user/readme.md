# @submilli/slack-user

A Slack Web API client that searches, reads, and acts as the authenticated
workspace user. This package is intended for per-user agent sessions.

## Blueprint and harness setup

```yaml
packages:
  - "@submilli/slack-user"

secrets:
  SLACK_USER_TOKEN:
    harness:
      required: true
```

Bind the user's OAuth token as `SLACK_USER_TOKEN` when creating the harness
session. The package reads it through `submilli:secrets`; no `auth_proxy` rule
is needed.

Run `submilli blueprint add-package @submilli/slack-user` to add the package
and scaffold its permissions. Review the generated `slack.com/user/*` grants
and allow only the operations the program needs. The namespace already
identifies the user context, so capability payloads contain only fields
operators can meaningfully filter, such as channel, user, file, and search
identifiers, page sizes, and time bounds.

The Slack app needs user-token scopes matching the selected operations. A broad
installation commonly includes search, conversation history/read, users,
files, chat, reactions, direct-message, and group-direct-message scopes.
`findUserByEmail` specifically needs `users:read.email`; direct messages need
`im:write` and `chat:write`; group direct messages need `mpim:write` and
`chat:write`.

## Read limits

Reads report how much they read, so a rule can cap and scope them:

| Operation | Fields |
| --- | --- |
| `listMessages` | `channelId`, `limit`, `cursor`, `oldest`, `latest` |
| `getThread` | `channelId`, `threadTs`, `limit`, `cursor` |
| `getMessage` | `channelId`, `ts`, `threadTs` |
| `listChannels`, `listUsers` | `limit`, `cursor` |
| `search` | `query`, `limit`, `cursor`, `contentTypes`, `channelTypes`, `contextChannelId`, `before`, `after`, `includeContextMessages` |
| `getFile` | `fileId` |
| `downloadFile` | `path`, `fileId` |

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
- `search` options are `null` when omitted, and Slack applies its default.
  `before` and `after` are whole Unix seconds from 0 to 9999999999. Any
  other value throws `invalid_ts`. `query` is the text as sent, including any Slack
  search modifiers such as `in:#general`, so a pattern on it limits the text,
  not the topic.

On a `null` field, `== null` holds and every other comparison fails. A cap
such as `limit <= 50` therefore also denies a call that omits `limit`, so the
caller must ask for an explicit page size. Under `not`, a failed comparison
holds, so pair a negative condition with a positive one. Rules that test only
`channelId` or `path`, or no field, keep their outcomes, and
`tests/policy/existing-rules.ts` checks that.

A rule sees one call at a time. It can bound each page and each time window,
but not the total read across pages or calls.

These rules let `main` read one channel in pages of at most 50 messages, from
1 January 2026 on, and search with queries that begin with the word `atlas`,
at most 20 results a page, asking for messages and never for files:

```yaml
permissions:
  main:
    - capability: slack.com/user/listMessages
      filter: channelId == "C0123456789" and limit <= 50 and oldest >= 1767225600
      action: allow
    - capability: slack.com/user/search
      filter: query glob "atlas *" and limit <= 20 and contentTypes contains "messages" and not (contentTypes contains "files")
      action: allow
```

## Development

Run:

```bash
submilli build test -p @submilli/slack-user
```

Put `SLACK_USER_TOKEN` in `.env` to enable live read tests. Set
`SLACK_TEST_CHANNEL` to an approved channel name to enable the channel
integration test.

## Policy tests

The scripts in `tests/policy/` run as a real `main` caller under restricted
blueprints of the same name, without a token or network:

- `user-ids.ts` shows that a blocked user ID is denied alone and inside a
  list, and that one argument holding a comma, a space, or a line break is
  rejected with `invalid_user_id` before the check.
- `read-limits.ts` shows rules that cap page size, allow only a first page,
  bound a time window, scope a search, and allow one file ID, and that an
  omitted `limit` or bound is denied by them.
- `existing-rules.ts` shows that rules naming only `channelId` or `path`, or
  no field, allow and deny the same calls whatever the new fields hold.

`cargo test -p submilli --test package_policy` runs them.

## Download destination policy

Downloads check the caller's `fs.write { path, max_bytes }` before credentials
or remote requests. Grant `main` a write rule for the intended VFS folder; this
check normalizes relative paths and `..` segments. The package's download
capability keeps its original `path` field for existing filters and also
reports `fileId`.

Slack downloads pass a 20 MB limit to the transfer.

`tests/policy/download-path.ts` verifies caller attribution and normalized paths
without credentials or network, under its matching blueprint.

Offline transfer and size-boundary contract checks run with Node 24's native
base64 feature enabled:

```sh
node --js-base-64 --test packages/slack-user/scripts/*.test.mjs
```
