import { label } from "submilli:test";
import secrets from "submilli:secrets";
import { patch } from "submilli:http";
import {
    addComment,
    appendBlocks,
    batchUpdate,
    createDocument,
    deleteComment,
    deleteCommentReply,
    extractTables,
    findText,
    getCommentRanges,
    getDocument,
    getTab,
    replaceAllText,
    replyToComment,
    toMarkdown,
    toPlainText,
    updateCommentPost,
} from "@submilli/google-docs";

function bestEffortTrashViaDrive(documentId: string, token: string): void {
    try {
        const headers = new Map<string, string>();
        headers.set("Authorization", "Bearer " + token);
        patch("https://www.googleapis.com/drive/v3/files/" + documentId, { trashed: true }, headers);
    } catch (_err) {
        // Token may only have Docs scope without Drive write access; ignore cleanup error.
    }
}

function main(): void {
    label("live Google Docs create, structured blocks, surgical batchUpdate, tabs, and readback");
    const token = secrets.get("GOOGLE_ACCESS_TOKEN");
    if (token === undefined) return;
    if (secrets.get("GOOGLE_LIVE_MUTATIONS") !== "true") return;

    const stamp = Temporal.Now.instant().epochMilliseconds.toString();
    let docId: string | undefined;
    try {
        const created = createDocument("Submilli Google Docs Test " + stamp, {
            blocks: [
                { kind: "title", content: "Submilli Docs Integration Test" },
                { kind: "heading", level: 2, content: "Overview" },
                {
                    kind: "paragraph",
                    content: [
                        { text: "Status: ", bold: true },
                        { text: "{{STATUS}}", foregroundColor: "#1a73e8", italic: true },
                        { text: " — built with " },
                        { text: "@submilli/google-docs", code: true },
                        { text: " (" },
                        { text: "Submilli", link: "https://submilli.ai" },
                        { text: ")." },
                    ],
                },
                {
                    kind: "bulletList",
                    items: [
                        {
                            content: "Parent item",
                            children: [{ content: [{ text: "Nested bold item", bold: true }] }],
                        },
                        { content: "Second item" },
                    ],
                },
                {
                    kind: "table",
                    headers: ["Metric", "Value"],
                    rows: [
                        ["Latency", "Sub-millisecond"],
                        ["Token", "{{STATUS}}"],
                    ],
                },
            ],
        });
        docId = created.documentId;
        assert(docId.length > 0, "created document has ID");
        assert(created.tabs.length >= 1, "created document has at least one tab");

        const plain1 = toPlainText(created);
        assert(plain1.includes("Submilli Docs Integration Test"), "title written");
        assert(plain1.includes("Nested bold item"), "nested list item written");
        assert(plain1.includes("Sub-millisecond"), "table populated");

        const tables1 = extractTables(created);
        assert(tables1.length === 1, "one table extracted");
        assert(tables1[0].rows === 3 && tables1[0].columns === 2, "table dimensions 3x2");
        assert(tables1[0].cells[0][0].text === "Metric", "header cell populated");
        assert(tables1[0].cells[1][1].text === "Sub-millisecond", "body cell populated");

        // Template replacement
        const rep = replaceAllText(docId, [{ find: "{{STATUS}}", replace: "GREEN", matchCase: true }]);
        assert(rep.totalOccurrencesChanged === 2, "replaced both placeholders, got " + rep.totalOccurrencesChanged.toString());

        // Append more structured blocks
        const appended = appendBlocks(docId, [
            { kind: "heading", level: 2, content: "Checklist" },
            { kind: "checklist", items: [{ content: "Verify surgical batchUpdate" }] },
        ]);
        assert(appended.requestsSent > 0, "appendBlocks sent requests");

        // Re-read using full Docs URL
        const docUrl = "https://docs.google.com/document/d/" + docId + "/edit";
        const readBack = getDocument(docUrl);
        assert(readBack !== null, "getDocument accepts full Docs URL");
        if (readBack === null) return;

        const md = toMarkdown(readBack);
        assert(md.includes("# Submilli Docs Integration Test"), "markdown renders title");
        assert(md.includes("## Overview"), "markdown renders H2");
        assert(md.includes("GREEN"), "markdown includes replaced placeholder");
        assert(md.includes("[Submilli](https://submilli.ai)"), "markdown preserves hyperlink");
        assert(md.includes("| **Metric** | **Value** |"), "markdown renders table");

        // Find exact UTF-16 range and perform surgical batchUpdate (style + clear color + named range + header + tab)
        const greenMatches = findText(readBack, "GREEN");
        assert(greenMatches.length === 2, "findText locates both GREEN occurrences");
        const firstTabId = readBack.tabs[0].tabProperties.tabId;

        const surgical = batchUpdate(docId, [
            {
                kind: "updateTextStyle",
                range: { startIndex: greenMatches[0].startIndex, endIndex: greenMatches[0].endIndex, tabId: firstTabId },
                style: { bold: true, foregroundColor: "#137333", italic: false },
            },
            {
                kind: "createNamedRange",
                name: "status_badge",
                range: { startIndex: greenMatches[0].startIndex, endIndex: greenMatches[0].endIndex, tabId: firstTabId },
            },
            {
                kind: "createHeader",
                type: "DEFAULT",
            },
            {
                kind: "addDocumentTab",
                title: "Notes",
            },
        ], { requiredRevisionId: readBack.revisionId });

        assert(surgical.replies.length === 4, "received 4 typed replies");
        assert(surgical.replies[1].kind === "createNamedRange", "reply 1 is createNamedRange");
        assert(surgical.replies[2].kind === "createHeader", "reply 2 is createHeader");
        assert(surgical.replies[3].kind === "addDocumentTab", "reply 3 is addDocumentTab");

        const namedRangeId = surgical.replies[1].kind === "createNamedRange" ? surgical.replies[1].namedRangeId : "";
        const headerId = surgical.replies[2].kind === "createHeader" ? surgical.replies[2].headerId : "";
        const notesTabId = surgical.replies[3].kind === "addDocumentTab" ? surgical.replies[3].tabProperties.tabId : "";
        assert(namedRangeId.length > 0, "namedRangeId returned");
        assert(headerId.length > 0, "headerId returned");
        assert(notesTabId.length > 0, "new tabId returned");

        // Update the new tab, write into header, replace named range, then clean up tab/header/namedRange
        const tabUpdates = batchUpdate(docId, [
            {
                kind: "insertText",
                location: { index: 1, tabId: notesTabId },
                text: "Notes tab content\n",
            },
            {
                kind: "updateDocumentTabProperties",
                tabId: notesTabId,
                properties: { title: "Release Notes" },
            },
            {
                kind: "insertText",
                location: { index: 0, segmentId: headerId, tabId: firstTabId },
                text: "CONFIDENTIAL",
            },
            {
                kind: "replaceNamedRangeContent",
                namedRangeId: namedRangeId,
                text: "VERIFIED",
                tabIds: [firstTabId],
            },
        ]);
        assert(tabUpdates.replies.length === 4, "tab/header/namedRange updates applied");

        const multiTabDoc = getDocument(docId);
        assert(multiTabDoc !== null, "re-read multi-tab doc");
        if (multiTabDoc !== null) {
            const notesTab = getTab(multiTabDoc, "Release Notes");
            assert(notesTab !== null, "renamed tab found by title");
            assert(toPlainText(multiTabDoc, { tabId: notesTabId }).includes("Notes tab content"), "second tab content readable");
            assert(toPlainText(multiTabDoc, { tabId: firstTabId, includeHeadersFooters: true }).includes("CONFIDENTIAL"), "header content readable");
            assert(toPlainText(multiTabDoc, { tabId: firstTabId }).includes("VERIFIED"), "named range replacement applied");
        }

        // Attach a native anchored comment, verify readback + anchor ranges, reply/resolve, and delete
        const verifiedMatches = multiTabDoc !== null ? findText(multiTabDoc, "VERIFIED", { tabId: firstTabId }) : [];
        assert(verifiedMatches.length >= 1, "found VERIFIED for anchored comment");
        const createdComment = addComment(docId, verifiedMatches[0], "Live anchored comment check");
        assert(createdComment.commentId.length > 0, "created comment has commentId");
        assert(createdComment.anchorId.length > 0, "created comment has non-empty anchorId");
        assert(createdComment.plainTextQuote === "VERIFIED", "plainTextQuote matches anchored text");

        const docWithComments = getDocument(docId, { includeComments: true });
        assert(docWithComments !== null, "re-read doc with comments");
        if (docWithComments !== null) {
            const matchedThread = docWithComments.comments.find((c) => c.commentId === createdComment.commentId);
            assert(matchedThread !== undefined, "created comment appears in doc.comments");
            if (matchedThread !== undefined) {
                assert(matchedThread.ranges !== undefined && matchedThread.ranges.length >= 1, "comment.ranges pre-populated on live anchor");
                const anchorRanges = getCommentRanges(docWithComments, matchedThread);
                assert(anchorRanges.length >= 1, "getCommentRanges resolves live anchor");
            }
        }
        updateCommentPost(docId, createdComment.commentId, createdComment.headPost.postId, "Edited live anchored comment check");
        const tempReply = replyToComment(docId, createdComment.commentId, { content: "Temporary reply" });
        assert(tempReply.postId.length > 0, "temporary comment reply created");
        deleteCommentReply(docId, createdComment.commentId, tempReply.postId);
        const afterEdit = getDocument(docId, { includeComments: true });
        assert(afterEdit !== null, "re-read doc after comment post update");
        if (afterEdit !== null) {
            const editedThread = afterEdit.comments.find((c) => c.commentId === createdComment.commentId);
            assert(editedThread !== undefined && editedThread.headPost.content === "Edited live anchored comment check", "edited head post persisted");
            if (editedThread !== undefined) {
                const deletedTempReply = editedThread.replies.find((r) => r.postId === tempReply.postId);
                assert(
                    deletedTempReply === undefined || deletedTempReply.deleted === true,
                    "deleted reply removed or marked deleted",
                );
            }
        }
        const reply = replyToComment(docId, createdComment.commentId, { content: "Looks good", commentAction: "RESOLVE" });
        assert(reply.postId.length > 0, "comment reply created");
        deleteComment(docId, createdComment.commentId);

        // Delete named range, header, and second tab
        batchUpdate(docId, [
            { kind: "deleteNamedRange", namedRangeId: namedRangeId, tabIds: [firstTabId] },
            { kind: "deleteHeader", headerId: headerId, tabId: firstTabId },
            { kind: "deleteTab", tabId: notesTabId },
        ]);
    } finally {
        if (docId !== undefined) {
            bestEffortTrashViaDrive(docId, token);
        }
    }
}
