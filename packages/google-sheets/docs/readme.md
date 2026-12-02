# Google Sheets

Use `@submilli/google-sheets` to work with Google Spreadsheets through the Sheets REST API v4:

<!-- submilli:if capability="submilli/google-sheets.getSpreadsheet" -->
- inspect spreadsheet metadata, tabs, named ranges, filters, charts, comments, and optional grid data
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-sheets.createSpreadsheet" -->
- create workbooks with optional initial tabs, headers, rows, header styling, and frozen rows
<!-- submilli:endif -->
<!-- submilli:if any="submilli/google-sheets.getValues submilli/google-sheets.batchGetValues" -->
- read single or multiple A1 value ranges
<!-- submilli:endif -->
<!-- submilli:if any="submilli/google-sheets.updateValues submilli/google-sheets.batchUpdateValues submilli/google-sheets.appendValues" -->
- overwrite or append typed cell values and formulas (`USER_ENTERED` by default)
<!-- submilli:endif -->
<!-- submilli:if any="submilli/google-sheets.clearValues submilli/google-sheets.batchClearValues" -->
- clear cell values while preserving formatting
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-sheets.batchUpdate" -->
- apply atomic typed `SheetUpdate[]` mutations (tabs, formatting, borders, merges, dimensions, sorting, filters, validation, named ranges, conditional formatting, protection, charts, and comments)
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-sheets.addComment" -->
- attach native cell-anchored comments directly to worksheet cells with `addComment`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-sheets.replyToComment" -->
- reply to, resolve, reopen, or reassign comments with `replyToComment`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-sheets.updateCommentPost" -->
- edit a comment's first post (`thread.headPost.postId`) or a reply (`reply.postId`) with `updateCommentPost`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-sheets.deleteComment" -->
- delete a comment thread with `deleteComment`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-sheets.deleteCommentReply" -->
- delete a single comment reply with `deleteCommentReply`
<!-- submilli:endif -->

Credentials are supplied internally by the package; never pass tokens to any function. Every spreadsheet-scoped function accepts either a raw `spreadsheetId` (same as `@submilli/google-drive` `file.id`) or a `https://docs.google.com/spreadsheets/d/<id>/...` URL. Failures throw `SheetsError` with `code` and `status`.

<!-- submilli:if capability="submilli/google-sheets.getSpreadsheet" -->

Pass `{ includeComments: true }` to `getSpreadsheet` to populate `spreadsheet.comments` and per-sheet `commentAnchors`. Each anchored comment already includes `comment.location` (`{ anchorId, sheetId, sheetTitle, range, a1 }`), so you can read `comment.location.a1` directly without a second lookup; `getCommentLocation(spreadsheet, anchorIdOrComment)` is also available for raw `anchorId` lookups.

<!-- submilli:endif -->

<!-- submilli:if any="submilli/google-sheets.createSpreadsheet submilli/google-sheets.updateValues submilli/google-sheets.batchUpdateValues submilli/google-sheets.appendValues submilli/google-sheets.clearValues submilli/google-sheets.batchClearValues submilli/google-sheets.batchUpdate submilli/google-sheets.addComment submilli/google-sheets.replyToComment submilli/google-sheets.updateCommentPost submilli/google-sheets.deleteComment submilli/google-sheets.deleteCommentReply" -->

Do not blindly retry mutations when the outcome is uncertain.

<!-- submilli:endif -->

<!-- submilli:if all="submilli/google-sheets.getSpreadsheet submilli/google-sheets.getValues" -->

## Reading rows as records and searching cells

```ts
import sheets from "@submilli/google-sheets";

function main(): void {
    const sheetUrl = "https://docs.google.com/spreadsheets/d/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms/edit";
    const meta = sheets.getSpreadsheet(sheetUrl);
    if (meta !== null) {
        const firstTab = meta.sheets[0].properties.title;
        const target = sheets.formatA1({
            sheetName: firstTab,
            startRowIndex: 0,
            endRowIndex: 100,
            startColumnIndex: 0,
            endColumnIndex: 5,
        });
        const range = sheets.getValues(meta.spreadsheetId, target);
        const rows = sheets.toRecords(range.values);
        const open = sheets.findCells(range.values, "Open", { sheetName: firstTab, exactMatch: true });
        console.log(rows.length, open.length, sheets.toMarkdown(range.values));
    }
}
```

<!-- submilli:endif -->

<!-- submilli:if all="submilli/google-sheets.createSpreadsheet submilli/google-sheets.appendValues" -->

## Creating a formatted workbook and appending rows

```ts
import sheets from "@submilli/google-sheets";

function main(): void {
    const workbook = sheets.createSpreadsheet("Q4 Pipeline", {
        timeZone: "UTC",
        sheets: [
            {
                title: "Deals",
                headers: ["Account", "Stage", "Amount", "Owner"],
                rows: [
                    ["Acme Corp", "Proposal", 42000, "Ada"],
                    ["Globex", "Closed Won", 18500, "Grace"],
                ],
                freezeHeaderRow: true,
                headerBackground: "#e8f0fe",
                autoResizeColumns: true,
            },
        ],
    });

    const extraRows = sheets.fromRecords(
        [{ Account: "Initech", Stage: "Discovery", Amount: 25000, Owner: "Linus" }],
        ["Account", "Stage", "Amount", "Owner"],
    );
    sheets.appendValues(workbook.spreadsheetId, "Deals!A:D", extraRows);
}
```

<!-- submilli:endif -->

<!-- submilli:if all="submilli/google-sheets.getSpreadsheet submilli/google-sheets.batchUpdate" -->

## Strongly-typed formatting, sorting, validation, and tabs with `batchUpdate`

```ts
import sheets from "@submilli/google-sheets";

function main(): void {
    const doc = sheets.getSpreadsheet("1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms");
    if (doc !== null) {
        const deals = sheets.getSheet(doc, "Deals");
        if (deals !== null) {
            const sheetId = deals.properties.sheetId;
            sheets.batchUpdate(doc.spreadsheetId, [
                {
                    kind: "repeatCell",
                    range: { sheetId: sheetId, startRowIndex: 1, endRowIndex: 50, startColumnIndex: 2, endColumnIndex: 3 },
                    cell: {
                        format: {
                            numberFormat: { type: "CURRENCY", pattern: "$#,##0" },
                            horizontalAlignment: "RIGHT",
                        },
                    },
                },
                {
                    kind: "setDataValidation",
                    range: { sheetId: sheetId, startRowIndex: 1, endRowIndex: 50, startColumnIndex: 1, endColumnIndex: 2 },
                    rule: {
                        condition: {
                            type: "ONE_OF_LIST",
                            values: [
                                { userEnteredValue: "Discovery" },
                                { userEnteredValue: "Proposal" },
                                { userEnteredValue: "Closed Won" },
                            ],
                        },
                        strict: true,
                        showCustomUi: true,
                    },
                },
                {
                    kind: "sortRange",
                    range: { sheetId: sheetId, startRowIndex: 1, endRowIndex: 50, startColumnIndex: 0, endColumnIndex: 4 },
                    sortSpecs: [{ dimensionIndex: 2, sortOrder: "DESCENDING" }],
                },
                {
                    kind: "addSheet",
                    title: "Summary",
                    frozenRowCount: 1,
                    tabColor: "#1a73e8",
                },
            ]);
        }
    }
}
```

<!-- submilli:endif -->

<!-- submilli:if all="submilli/google-sheets.getSpreadsheet submilli/google-sheets.addComment" -->

## Anchoring and inspecting cell comments

```ts
import sheets from "@submilli/google-sheets";

function main(): string {
    const doc = sheets.getSpreadsheet("1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms", {
        includeComments: true,
    });
    if (doc === null) return "Spreadsheet not found";
    const deals = sheets.getSheet(doc, "Deals");
    if (deals === null) return "Deals tab not found";
    const anchored: string[] = [];
    for (const comment of doc.comments) {
        if (comment.location !== undefined) {
            anchored.push(comment.location.a1 + ": " + comment.headPost.content);
        }
    }
    const thread = sheets.addComment(
        doc.spreadsheetId,
        { sheetId: deals.properties.sheetId, rowIndex: 1, columnIndex: 2 },
        "Please verify Q4 forecast amount.",
    );
    return anchored.length.toString() + " anchored; added " + thread.commentId + ": " + thread.plainTextQuote;
}
```

<!-- submilli:endif -->
