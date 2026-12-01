# `@submilli/google-sheets`

Typed Google Sheets REST API v4 client for Submilli scripts and agents.

## What It Provides

- **Full typed spreadsheet model:** `getSpreadsheet` and `createSpreadsheet` return strongly-typed `Spreadsheet`, `Sheet`, `GridData`, `CellData`, `CellFormat`, `NamedRange`, `BasicFilter`, `FilterView`, `ConditionalFormatRule`, `ProtectedRange`, `EmbeddedChart`, and native cell-anchored `CommentThread` / `CommentAnchor` structures using plain CSS hex colors (`#RRGGBB`).
- **Fast typed Values API:** `getValues`, `batchGetValues`, `updateValues`, `batchUpdateValues`, `appendValues`, `clearValues`, and `batchClearValues` read and write `CellValue[][]` (`string | number | boolean | null`) using A1 notation, defaulting writes to `USER_ENTERED` so numbers, dates, booleans, and `=FORMULAS` work naturally.
- **Typed `batchUpdate` mutations & native comments:** Pass a discriminated union `SheetUpdate[]` covering tabs, cell values/formatting, borders, merges, copy/cut/paste, auto-fill, find/replace, rows/columns, sorting, filters, data validation, named ranges, conditional formatting, protection, charts, and native cell-anchored comments (`insertComment`, `addCommentReply`, `updateCommentPost`, `deleteComment`, `deleteCommentReply`), or use the ergonomic `addComment`, `replyToComment`, `updateCommentPost`, `deleteComment`, and `deleteCommentReply` helpers. Every style/property patch automatically computes Google's `fields` mask; pass `null` on clearable fields to reset them.
- **One-call workbook creation:** `createSpreadsheet(title, { sheets })` creates multi-tab spreadsheets with initial headers, data rows, frozen/shaded header rows, and optional column auto-resizing.
- **Pure in-memory helpers:** `getSheet`, `getCommentLocation`, `toRecords`, `fromRecords`, `toMarkdown`, `toCsv`, `findCells`, `columnToLetter`, `letterToColumn`, `parseA1`, and `formatA1`.
- **Unified spreadsheet references:** Every spreadsheet-scoped function accepts either a raw `spreadsheetId` (same as `@submilli/google-drive` `file.id`) or a `https://docs.google.com/spreadsheets/d/<id>/...` URL.

## Setup

Install the package and grant only the capabilities your script needs:

```sh
submilli install submilli/submilli-runtime @submilli/google-sheets
submilli blueprint add-package @submilli/google-sheets --no-capabilities
submilli blueprint capability list @submilli/google-sheets
submilli blueprint capability add submilli/google-sheets.getValues
```

Bind a Google OAuth 2.0 access token with a Sheets scope (`https://www.googleapis.com/auth/spreadsheets` for full read/write, or `spreadsheets.readonly` for reads) as `GOOGLE_ACCESS_TOKEN`:

```sh
submilli run script.ts --env-var GOOGLE_ACCESS_TOKEN
```

## Capabilities

| Capability | Fields | Purpose |
| --- | --- | --- |
| `submilli/google-sheets.getSpreadsheet` | `spreadsheetId` | Read spreadsheet metadata, optional grid data, and optional comments (`null` on 404). |
| `submilli/google-sheets.createSpreadsheet` | `{}` | Create a new spreadsheet (optionally with initial tabs, headers, and rows). |
| `submilli/google-sheets.getValues` | `spreadsheetId` | Read cell values from one A1 range. |
| `submilli/google-sheets.batchGetValues` | `spreadsheetId` | Read cell values from multiple A1 ranges in one request. |
| `submilli/google-sheets.updateValues` | `spreadsheetId` | Overwrite cell values in one A1 range. |
| `submilli/google-sheets.batchUpdateValues` | `spreadsheetId` | Overwrite cell values in multiple A1 ranges in one request. |
| `submilli/google-sheets.appendValues` | `spreadsheetId` | Append rows after the last row of a table range. |
| `submilli/google-sheets.clearValues` | `spreadsheetId` | Clear values in one A1 range (preserving formatting). |
| `submilli/google-sheets.batchClearValues` | `spreadsheetId` | Clear values in multiple A1 ranges (preserving formatting). |
| `submilli/google-sheets.batchUpdate` | `spreadsheetId` | Apply typed `SheetUpdate[]` structural, formatting, and comment mutations. |
| `submilli/google-sheets.addComment` | `spreadsheetId` | Attach a native cell-anchored comment to a worksheet cell. |
| `submilli/google-sheets.replyToComment` | `spreadsheetId` | Reply to, resolve, reopen, or reassign a comment thread. |
| `submilli/google-sheets.updateCommentPost` | `spreadsheetId` | Edit a comment's first post (`thread.headPost.postId`) or a reply (`reply.postId`). |
| `submilli/google-sheets.deleteComment` | `spreadsheetId` | Delete a comment thread and all of its replies. |
| `submilli/google-sheets.deleteCommentReply` | `spreadsheetId` | Delete a single reply post from a comment thread. |

## Network & Secrets

- **Secret:** `GOOGLE_ACCESS_TOKEN`
- **HTTP:** `GET`, `POST`, `PUT` on `sheets.googleapis.com`
- **Filesystem:** None

## Tests

```sh
# Offline unit tests + doc examples
submilli build test --skip-network -p @submilli/google-sheets

# HTTP request/response wire contract tests
node --test packages/google-sheets/scripts/contract.test.mjs

# Blueprint capability policy tests
SUBMILLI_SKIP_HTTP_TESTS=1 SUBMILLI_FULL_TEST=0 cargo test -p submilli --test package_policy policy_scripts_pass_under_their_blueprints

# Live Google Sheets read + mutation tests (trashes temporary sheet via Drive if Drive scope is present)
GOOGLE_LIVE_MUTATIONS=true submilli build test -p @submilli/google-sheets --env-file .env --env-var GOOGLE_LIVE_MUTATIONS
```
