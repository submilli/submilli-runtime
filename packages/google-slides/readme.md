# @submilli/google-slides

Synchronous, strongly-typed Google Slides API v1 client: normalized presentation
and slide models (shapes, tables, images, groups, speaker notes), read helpers
(`getPresentation`, `getPage`, `getThumbnail`, `extractText`), write operations
(`createPresentation`, `replaceAllText`, `updateSpeakerNotes`, `duplicateSlide`,
`deleteSlide`, and typed `batchUpdate` with automatic field masks and a `raw`
escape hatch), and pure in-memory helpers (`extractPresentationText`,
`toMarkdown`, `getSlide`, `getSpeakerNotes`, `findText`).

## Google and blueprint setup

Enable the Google Slides API for the OAuth client. For full read/write access,
request:

```text
https://www.googleapis.com/auth/presentations
```

Use `https://www.googleapis.com/auth/presentations.readonly` for read-only
workflows, or `https://www.googleapis.com/auth/drive.file` to limit access to
presentations created or explicitly opened by the app.

A Google Slides presentation's `presentationId` is the same as its Google Drive
`file.id` from `@submilli/google-drive`. All `@submilli/google-slides`
operations also accept a full `https://docs.google.com/presentation/d/<id>/...`
URL and normalize it to the canonical `presentationId` before capability checks
and API calls. Copying decks, sharing, and file-level comments remain in
`@submilli/google-drive`.

Declare the package and harness-bound access token:

```yaml
packages:
  - "@submilli/google-slides"

secrets:
  GOOGLE_ACCESS_TOKEN:
    harness:
      required: true
```

Bind the OAuth access token as `GOOGLE_ACCESS_TOKEN` when creating the harness
session. The package does not refresh tokens, so the harness must replace
expired tokens. It reads the token through `submilli:secrets`; no `auth_proxy`
rule is needed.

Run `submilli blueprint add-package @submilli/google-slides` to scaffold the
package's permissions, then review the generated operation grants.

## Development

Run offline package tests:

```bash
submilli build test --skip-network -p @submilli/google-slides
```

Run offline mocked-host contract tests:

```bash
node --test packages/google-slides/scripts/contract.test.mjs
```

Run live tests against Google Slides when `.env` contains `GOOGLE_ACCESS_TOKEN`
(set `GOOGLE_LIVE_MUTATIONS=true` to also run the create/write/update test):

```bash
GOOGLE_LIVE_MUTATIONS=true submilli build test -p @submilli/google-slides --env-file .env --env-var GOOGLE_LIVE_MUTATIONS
```

## Policy tests

The script in `tests/policy/access.ts` runs as a real `main` caller under its
matching restricted blueprint (`tests/policy/access.yaml`), without a token or
network, verifying that raw IDs and `docs.google.com/presentation` URLs
normalize to the checked `presentationId`, per-slide and `batchUpdate`
(`requestTypes` / `requestCount`) filters enforce least privilege before reading
secrets, and malformed IDs or URLs are rejected before capability checks.

`cargo test -p submilli --test package_policy` runs it.
