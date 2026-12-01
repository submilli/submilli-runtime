# @submilli/google-docs

Synchronous, strongly-typed Google Docs API v1 client: full discriminated-union
types for every document component, typed `DocUpdate` mutations (including native
anchored comments and suggested edits) with automatic Google field masks,
zero-index-math `DocBlock` writers, comment helpers (`addComment`,
`replyToComment`, `updateCommentPost`, `deleteComment`, `deleteCommentReply`),
and pure reading/search helpers (`toMarkdown`, `toPlainText`, `extractTables`,
`findText`, `getCommentRanges`).

## Google and blueprint setup

Enable the Google Docs API for the OAuth client. For full read/write access,
request:

```text
https://www.googleapis.com/auth/documents
```

Use `https://www.googleapis.com/auth/documents.readonly` for read-only workflows,
or `https://www.googleapis.com/auth/drive.file` to limit access to documents
created or explicitly opened by the app.

A Google Doc's `documentId` is the same as its Google Drive `file.id` from
`@submilli/google-drive`. All `@submilli/google-docs` operations also accept a
full `https://docs.google.com/document/d/<id>/...` URL and normalize it to the
canonical `documentId` before capability checks and API calls.

Declare the package and harness-bound access token:

```yaml
packages:
  - "@submilli/google-docs"

secrets:
  GOOGLE_ACCESS_TOKEN:
    harness:
      required: true
```

Bind the OAuth access token as `GOOGLE_ACCESS_TOKEN` when creating the harness
session. The package does not refresh tokens, so the harness must replace
expired tokens. It reads the token through `submilli:secrets`; no `auth_proxy`
rule is needed.

Run `submilli blueprint add-package @submilli/google-docs` to scaffold the
package's permissions, then review the generated operation grants.

## Development

Run offline package tests:

```bash
submilli build test --skip-network -p @submilli/google-docs
```

Run offline mocked-host contract tests:

```bash
node --test packages/google-docs/scripts/contract.test.mjs
```

Run live tests against Google Docs when `.env` contains `GOOGLE_ACCESS_TOKEN`
(set `GOOGLE_LIVE_MUTATIONS=true` to also run the create/write/update test):

```bash
GOOGLE_LIVE_MUTATIONS=true submilli build test -p @submilli/google-docs --env-file .env --env-var GOOGLE_LIVE_MUTATIONS
```

## Policy tests

The script in `tests/policy/access.ts` runs as a real `main` caller under its
matching restricted blueprint (`tests/policy/access.yaml`), without a token or
network, verifying that raw IDs and `docs.google.com` URLs normalize to the
checked `documentId`, disallowed documents are denied before reading secrets,
and malformed IDs/URLs are rejected before capability checks.

`cargo test -p submilli --test package_policy` runs it.
