# Google Docs

Use `@submilli/google-docs` to read, create, and update Google Docs with full
types for every document component and every update.

<!-- submilli:if capability="submilli/google-docs.getDocument" -->
- read full typed documents (tabs, paragraphs, tables, styles, lists, smart chips) with `getDocument`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.createDocument" -->
- create new documents (optionally pre-populated with typed blocks) with `createDocument`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.appendBlocks" -->
- append structured headings, styled text, lists, tables, and images with `appendBlocks`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.insertBlocks" -->
- insert structured blocks at a specific index or segment with `insertBlocks`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.replaceAllText" -->
- fill templates or replace text across tabs with `replaceAllText`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.batchUpdate" -->
- run arbitrary typed `DocUpdate` mutations (styles, tables, headers/footers, named ranges, tabs, comments, and suggested edits) with `batchUpdate`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.addComment" -->
- attach native text-anchored comments directly to ranges with `addComment`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.replyToComment" -->
- reply to, resolve, reopen, or reassign comments with `replyToComment`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.updateCommentPost" -->
- edit a comment's first post (`thread.headPost.postId`) or a reply (`reply.postId`) with `updateCommentPost`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.deleteComment" -->
- delete a comment thread with `deleteComment`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.deleteCommentReply" -->
- delete a single comment reply with `deleteCommentReply`
<!-- submilli:endif -->

Every operation accepts either a raw `documentId` (same as Google Drive
`file.id` from `@submilli/google-drive`) or a `docs.google.com/document/d/<id>/...`
URL. Dimensions use plain numbers in points (`*Pt`), and colors accept CSS hex
strings such as `"#1a73e8"` (or `null` in style patches to clear).

<!-- submilli:if capability="submilli/google-docs.getDocument" -->

`getDocument` always fetches all tabs (`includeTabsContent=true`) and returns
`null` on 404. Pass `{ includeComments: true }` to also populate `doc.comments`
(with anchored UTF-16 `comment.ranges` pre-resolved on each anchored thread),
`doc.suggestions`, and per-tab `commentAnchors` (automatically enabling
`suggestionsViewMode: "SUGGESTIONS_INLINE"` as required by Google Docs).

<!-- submilli:endif -->
<!-- submilli:if any="submilli/google-docs.getDocument submilli/google-docs.createDocument" -->

Use the pure in-memory helpers on any `Document`:
- `toMarkdown(doc)` and `toPlainText(doc)` for readable content
- `findText(doc, query)` to get exact UTF-16 `{ startIndex, endIndex, tabId, segmentId }` ranges for surgical `batchUpdate` edits or `addComment`
- `getCommentRanges(doc, anchorIdOrComment)` to look up anchored UTF-16 ranges by raw `anchorId` or thread (also pre-populated on `comment.ranges`)
- `extractTables(doc)` to inspect tables with each cell's text and UTF-16 indices
- `getTab(doc, tabIdOrTitle)` and `flattenTabs(doc)` for multi-tab navigation

<!-- submilli:endif -->

<!-- submilli:if capability="submilli/google-docs.batchUpdate" -->

In `batchUpdate`, style patches derive Google's `fields` mask automatically from
the properties you supply. When submitting multiple index-based edits in one
batch, order them from highest `startIndex` to lowest so earlier edits do not
shift later indices. Pass `requiredRevisionId: doc.revisionId` for optimistic
concurrency control, or `writeMode: "SUGGEST"` to submit changes as reviewable
suggested edits.

<!-- submilli:endif -->

Credentials are supplied internally; never request, accept, or pass an access
token in package calls. Failures throw `DocsError`.

<!-- submilli:if any="submilli/google-docs.createDocument submilli/google-docs.appendBlocks submilli/google-docs.insertBlocks submilli/google-docs.replaceAllText submilli/google-docs.batchUpdate submilli/google-docs.addComment submilli/google-docs.replyToComment submilli/google-docs.updateCommentPost submilli/google-docs.deleteComment submilli/google-docs.deleteCommentReply" -->

Do not blindly retry mutations when the outcome is uncertain.

<!-- submilli:endif -->

<!-- submilli:if capability="submilli/google-docs.getDocument" -->

## Example

Read a Google Doc as Markdown and locate a heading range.

```ts
import docs from "@submilli/google-docs";

function main(): string {
    const doc = docs.getDocument("https://docs.google.com/document/d/1abcDefGhiJkl/edit");
    if (doc === null) return "Document not found";
    const matches = docs.findText(doc, "Summary");
    return doc.title + " (" + matches.length.toString() + " matches)\n\n" + docs.toMarkdown(doc);
}
```

<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.appendBlocks" -->

## Example: Append structured content

Append a heading, styled paragraph, checklist, and table without computing UTF-16 indices.

```ts
import docs from "@submilli/google-docs";

function main(): string {
    const result = docs.appendBlocks("1abcDefGhiJkl", [
        { kind: "heading", level: 2, content: "Weekly Update" },
        {
            kind: "paragraph",
            content: [
                { text: "Status: ", bold: true },
                { text: "On track", foregroundColor: "#137333", bold: true },
            ],
        },
        {
            kind: "checklist",
            items: [{ content: "Ship @submilli/google-docs" }],
        },
        {
            kind: "table",
            headers: ["Item", "Owner"],
            rows: [["Docs package", "Submilli"]],
        },
    ]);
    return result.revisionId;
}
```

<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-docs.batchUpdate" -->

## Example: Surgical typed update

Style a range and clear an old hyperlink in one atomic `batchUpdate`.

```ts
import docs from "@submilli/google-docs";

function main(): string {
    const res = docs.batchUpdate("1abcDefGhiJkl", [
        {
            kind: "updateTextStyle",
            range: { startIndex: 1, endIndex: 14 },
            style: { bold: true, fontSizePt: 14, foregroundColor: "#1a73e8", link: null },
        },
    ]);
    return res.revisionId;
}
```

<!-- submilli:endif -->
<!-- submilli:if all="submilli/google-docs.getDocument submilli/google-docs.addComment" -->

## Example: Anchor a comment to specific text

Find an exact text range with `findText` and attach a native highlighted comment with `addComment`.

```ts
import docs from "@submilli/google-docs";

function main(): string {
    const doc = docs.getDocument("1abcDefGhiJkl", { includeComments: true });
    if (doc === null) return "Document not found";
    const matches = docs.findText(doc, "overdue risk items");
    if (matches.length === 0) return "Text not found";
    const thread = docs.addComment(doc.documentId, matches[0], "Please add owners and due dates.");
    return thread.commentId + ": " + thread.plainTextQuote;
}
```

<!-- submilli:endif -->
