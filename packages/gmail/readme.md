# @submilli/gmail

Synchronous Gmail helpers for profiles, search, triage, messages, threads,
drafts, sending, labels, and VFS attachment downloads.

## Google and blueprint setup

Enable the Gmail API for the OAuth client. For the full package surface,
request:

```text
https://www.googleapis.com/auth/gmail.modify
```

Use `https://www.googleapis.com/auth/gmail.readonly` for reads,
`https://www.googleapis.com/auth/gmail.compose` for drafts and sending, or
`https://www.googleapis.com/auth/gmail.send` for send-only deployments.

Declare the package and harness-bound access token:

```yaml
packages:
  - "@submilli/gmail"

secrets:
  GOOGLE_ACCESS_TOKEN:
    harness:
      required: true
```

Bind the OAuth access token as `GOOGLE_ACCESS_TOKEN` when creating the harness
session. The package does not refresh tokens, so the harness must replace
expired tokens. It reads the token through `submilli:secrets`; no `auth_proxy`
rule is needed.

Run `submilli blueprint add-package @submilli/gmail` to scaffold the package's
permissions, then review the generated operation grants.

## Recipient policy

`sendEmail`, `createDraft`, `reply`, `createReplyDraft`, and `sendDraft` each
report one field, `recipients`: every address the message goes to, across To,
Cc, and Bcc, with each address once.

| Operation | `recipients` |
| --- | --- |
| `sendEmail`, `createDraft` | The `to`, `cc`, and `bcc` inputs |
| `reply`, `createReplyDraft` | The To and Cc resolved from the original message |
| `sendDraft` | The To, Cc, and Bcc headers of the stored draft, read before the check |

```yaml
permissions:
  main:
    - capability: submilli/gmail.sendEmail
      filter: not (recipients contains "legal@example.com")
      action: allow
```

Addresses are bare. `to`, `cc`, and `bcc` take one address per entry; an entry
with a display name, angle brackets, a comma, a line break, or other address
syntax is rejected with `invalid_recipient` before the check. Spaces and tabs
around an entry are removed; any other whitespace, inside or around the
address, is rejected the same way.
An address holds printable ASCII characters only, so an internationalized
address, in an entry or in a message or draft header, is rejected the same way.
Replies take the bare addresses from the original message's headers and drop
display names. The message headers are written from the same lists the check
reported.

Every address is lowercased and loses any dot after its domain, in the check
and in the message alike, so `Legal@Example.com.` is checked and sent as
`legal@example.com`. Write the addresses in a filter in lowercase. Addresses
that a provider treats as one mailbox in other ways, such as `+tag` suffixes or
dots in a Gmail local part, remain different addresses to a filter.

`sendEmail` and `createDraft` also report `from`: the one bare address the
caller set, normalized the same way, or null when the message is sent as the
account itself. A `from` that is not one bare address is rejected with
`invalid_sender`.

`sendDraft` sends the draft Gmail stores, so its check reads that draft's
headers. A draft whose To, Cc, or Bcc header is not a plain list of `address`
or `Name <address>` is refused with `invalid_recipient` and is not sent.

## Development

Run:

```bash
submilli build test -p @submilli/gmail
```

Live reads run when `.env` contains `GOOGLE_ACCESS_TOKEN`. The send test also
requires `GOOGLE_LIVE_MUTATIONS=true` and an explicitly approved
`GOOGLE_TEST_EMAIL_RECIPIENT`.

## Policy tests

The TypeScript policy tests in `tests/policy/` run as a real `main` caller under
restricted blueprints. Each script has a blueprint of the same name:

- `recipients.ts` shows that a blocked address is denied in To, in Cc, and in
  Bcc; that an allowed message reaches a deliberately denied credential
  boundary; that an address in another case or with a dot after its domain is
  the same address; that an entry holding a comma, a line break, or a display
  name is rejected; and that `to` is read once even when it answers differently on each
  read.
- `sender.ts` shows that `sendEmail` and `createDraft` are held to a rule on
  `from`, that a value holding a second address is rejected, and that `from`
  is read once.
- `request-values.ts` shows that the message the package builds goes to the
  recipients the policy approved. The package reads a placeholder token from
  the local secret store, and the blueprint tells the message to the allowed list
  from a longer one by the size of the request body.

These tests need no real token or network. Run from the repository root in an
isolated local package store:

```sh
gmail_test_home=$(mktemp -d)
SUBMILLI_HOME="$gmail_test_home" cargo run -p submilli -- build publish-local -p @submilli/gmail
SUBMILLI_HOME="$gmail_test_home" cargo run -p submilli -- run packages/gmail/tests/policy/recipients.ts --blueprint packages/gmail/tests/policy/recipients.yaml
printf %s policy-placeholder | SUBMILLI_HOME="$gmail_test_home" cargo run -p submilli -- secret put policy-token
SUBMILLI_HOME="$gmail_test_home" cargo run -p submilli -- run packages/gmail/tests/policy/request-values.ts --blueprint packages/gmail/tests/policy/request-values.yaml
```

These are separate commands because `build test` uses an unrestricted policy;
its ordinary unit tests cannot prove a `main` caller is constrained.
`cargo test -p submilli --test package_policy` runs them all.

## Stored-draft sender policy

`sendDraft` checks `from` resolved from the stored From header as well as all To,
Cc and Bcc recipients. Display names are parsed, mailbox case and trailing domain
dots are normalized, and duplicate or ambiguous From headers are refused. Missing
From is null, meaning Gmail chooses the authenticated account's default sender.
An allow rule naming an alias therefore rejects a missing sender. Metadata is
read before the send check; denial prevents the send request.

```sh
node --js-base-64 --test packages/gmail/scripts/contract.test.mjs
```

## Download destination policy

Downloads check the caller's `fs.write { path, max_bytes }` before credentials
or remote requests. Grant `main` a write rule for the intended VFS folder; this
check normalizes relative paths and `..` segments. The package's download
capability keeps its original `path` field for existing filters.

Attachment downloads are limited to 20 MB of decoded bytes. Oversized base64url
input or decoded content throws `GmailError` with code `attachment_too_large`
without writing the destination.

`tests/policy/download-path.ts` verifies caller attribution and normalized paths
without credentials or network, under its matching blueprint.

Offline transfer and size-boundary contract checks run with Node 24's native
base64 feature enabled:

```sh
node --js-base-64 --test packages/gmail/scripts/*.test.mjs
```
