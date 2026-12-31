import { label } from "submilli:test";
import secrets from "submilli:secrets";
import {
    CommentAnchor,
    DocBlock,
    DocUpdate,
    DocsError,
    Document,
    DocumentSegment,
    InsertCommentUpdate,
    ParagraphElement,
    addComment,
    appendBlocks,
    batchUpdate,
    createDocument,
    deleteComment,
    deleteCommentReply,
    extractTables,
    findText,
    flattenTabs,
    getCommentRanges,
    getDocument,
    getTab,
    insertBlocks,
    replaceAllText,
    replyToComment,
    toMarkdown,
    toPlainText,
    updateCommentPost,
} from "@submilli/google-docs";

function textRun(startIndex: number, endIndex: number, text: string, bold?: boolean, url?: string): ParagraphElement {
    return {
        startIndex: startIndex,
        endIndex: endIndex,
        content: { kind: "textRun", text: text },
        textStyle: {
            bold: bold,
            link: url !== undefined ? { kind: "url", url: url } : undefined,
        },
        suggestedInsertionIds: [],
        suggestedDeletionIds: [],
    };
}

function sampleDocument(): Document {
    const anchors = new Map<string, CommentAnchor>();
    anchors.set("kix.anc1", {
        anchorId: "kix.anc1",
        ranges: [{ startIndex: 24, endIndex: 36 }],
    });
    return {
        documentId: "doc-123",
        title: "Quarterly Plan",
        revisionId: "rev-1",
        suggestionsViewMode: "SUGGESTIONS_INLINE",
        commentsViewMode: "COMMENTS_VIEW_MODE_INCLUDED",
        tabs: [
            {
                tabProperties: { tabId: "t.0", title: "Overview", index: 0, nestingLevel: 0 },
                documentTab: {
                    body: {
                        content: [
                            { kind: "sectionBreak", startIndex: 0, endIndex: 1, sectionBreak: { sectionStyle: { columnProperties: [] } } },
                            {
                                kind: "paragraph",
                                startIndex: 1,
                                endIndex: 16,
                                paragraph: {
                                    paragraphStyle: { namedStyleType: "HEADING_1" },
                                    positionedObjectIds: [],
                                    elements: [textRun(1, 16, "Quarterly Plan\n")],
                                },
                            },
                            {
                                kind: "paragraph",
                                startIndex: 16,
                                endIndex: 37,
                                paragraph: {
                                    paragraphStyle: { namedStyleType: "NORMAL_TEXT" },
                                    positionedObjectIds: [],
                                    elements: [
                                        textRun(16, 24, "Status: ", true),
                                        textRun(24, 36, "On Track Now", undefined, "https://example.com/status"),
                                        textRun(36, 37, "\n"),
                                    ],
                                },
                            },
                            {
                                kind: "table",
                                startIndex: 37,
                                endIndex: 60,
                                table: {
                                    rows: 2,
                                    columns: 2,
                                    tableStyle: { tableColumnProperties: [] },
                                    tableRows: [
                                        {
                                            startIndex: 38,
                                            endIndex: 49,
                                            tableRowStyle: { tableHeader: true },
                                            tableCells: [
                                                {
                                                    startIndex: 39,
                                                    endIndex: 44,
                                                    tableCellStyle: { rowSpan: 1, columnSpan: 1 },
                                                    content: [
                                                        {
                                                            kind: "paragraph",
                                                            startIndex: 40,
                                                            endIndex: 44,
                                                            paragraph: {
                                                                paragraphStyle: {},
                                                                positionedObjectIds: [],
                                                                elements: [textRun(40, 44, "Key\n", true)],
                                                            },
                                                        },
                                                    ],
                                                },
                                                {
                                                    startIndex: 44,
                                                    endIndex: 49,
                                                    tableCellStyle: { rowSpan: 1, columnSpan: 1 },
                                                    content: [
                                                        {
                                                            kind: "paragraph",
                                                            startIndex: 45,
                                                            endIndex: 49,
                                                            paragraph: {
                                                                paragraphStyle: {},
                                                                positionedObjectIds: [],
                                                                elements: [textRun(45, 49, "Val\n", true)],
                                                            },
                                                        },
                                                    ],
                                                },
                                            ],
                                        },
                                        {
                                            startIndex: 49,
                                            endIndex: 59,
                                            tableRowStyle: {},
                                            tableCells: [
                                                {
                                                    startIndex: 50,
                                                    endIndex: 54,
                                                    tableCellStyle: { rowSpan: 1, columnSpan: 1 },
                                                    content: [
                                                        {
                                                            kind: "paragraph",
                                                            startIndex: 51,
                                                            endIndex: 54,
                                                            paragraph: {
                                                                paragraphStyle: {},
                                                                positionedObjectIds: [],
                                                                elements: [textRun(51, 54, "Q4\n")],
                                                            },
                                                        },
                                                    ],
                                                },
                                                {
                                                    startIndex: 54,
                                                    endIndex: 59,
                                                    tableCellStyle: { rowSpan: 1, columnSpan: 1 },
                                                    content: [
                                                        {
                                                            kind: "paragraph",
                                                            startIndex: 55,
                                                            endIndex: 59,
                                                            paragraph: {
                                                                paragraphStyle: {},
                                                                positionedObjectIds: [],
                                                                elements: [textRun(55, 59, "100\n")],
                                                            },
                                                        },
                                                    ],
                                                },
                                            ],
                                        },
                                    ],
                                },
                            },
                        ],
                    },
                    segments: new Map(),
                    documentStyle: {},
                    namedStyles: [],
                    lists: new Map(),
                    namedRanges: new Map(),
                    inlineObjects: new Map(),
                    positionedObjects: new Map(),
                    commentAnchors: anchors,
                },
                childTabs: [
                    {
                        tabProperties: { tabId: "t.1", title: "Appendix", index: 0, nestingLevel: 1, parentTabId: "t.0" },
                        documentTab: {
                            body: { content: [] },
                            segments: new Map(),
                            documentStyle: {},
                            namedStyles: [],
                            lists: new Map(),
                            namedRanges: new Map(),
                            inlineObjects: new Map(),
                            positionedObjects: new Map(),
                            commentAnchors: new Map(),
                        },
                        childTabs: [],
                    },
                ],
            },
        ],
        comments: [
            {
                commentId: "c1",
                anchorId: "kix.anc1",
                plainTextQuote: "On Track Now",
                status: "OPEN",
                headPost: {
                    postId: "p1",
                    content: "Verify status",
                    contentHtml: "Verify status",
                    author: { displayName: "Ada", anonymous: false, me: true },
                    createTime: "2026-11-30T10:00:00Z",
                    updateTime: "2026-11-30T10:00:00Z",
                    deleted: false,
                    fromImportedDocument: false,
                    fromCopiedDocument: false,
                    fromDocumentComparison: false,
                },
                replies: [],
            },
        ],
        suggestions: [],
    };
}

function failure(action: () => void): string {
    try {
        action();
    } catch (e) {
        if (e instanceof DocsError) return e.code;
        return "unexpected";
    }
    return "none";
}

function main(): void {
    label("DocsError preserves stable fields");
    const err = new DocsError("PERMISSION_DENIED", "forbidden", 403);
    assert(err.code === "PERMISSION_DENIED", "code preserved");
    assert(err.status === 403, "status preserved");

    label("pure document helpers inspect tabs, text, markdown, tables, and ranges");
    const doc = sampleDocument();
    assert(flattenTabs(doc).length === 2, "flattens parent and child tab");
    assert(getTab(doc, "t.1")?.tabProperties.title === "Appendix", "finds tab by ID");
    assert(getTab(doc, "Overview")?.tabProperties.tabId === "t.0", "finds tab by title");
    assert(getTab(doc, "Missing") === null, "returns null for missing tab");

    const plain = toPlainText(doc, { tabId: "t.0" });
    assert(plain.includes("Quarterly Plan"), "plain text has heading");
    assert(plain.includes("Status: On Track Now"), "plain text joins adjacent runs");
    assert(plain.includes("Q4\t100"), "plain text formats table rows");

    const md = toMarkdown(doc, { tabId: "t.0" });
    assert(md.includes("# Quarterly Plan"), "markdown renders H1");
    assert(md.includes("**Status:** [On Track Now](https://example.com/status)"), "markdown renders bold and link");
    assert(md.includes("| **Key** | **Val** |"), "markdown renders table header");

    const tables = extractTables(doc, { tabId: "t.0" });
    assert(tables.length === 1, "extracts one table");
    assert(tables[0].startIndex === 37, "preserves table startIndex");
    assert(tables[0].cells[1][0].text === "Q4", "extracts cell text");
    assert(tables[0].cells[1][0].contentStartIndex === 51, "extracts cell contentStartIndex");

    // Cross-run search ("Status: On Track" spans two textRuns!)
    const matches = findText(doc, "Status: On Track");
    assert(matches.length === 1, "finds text spanning multiple styled runs");
    assert(matches[0].startIndex === 16, "exact startIndex");
    assert(matches[0].endIndex === 32, "exact endIndex");
    assert(matches[0].tabId === "t.0", "preserves tabId");

    // Case-insensitive search inside table cell
    const q4 = findText(doc, "q4", { matchCase: false });
    assert(q4.length === 1 && q4[0].startIndex === 51 && q4[0].endIndex === 53, "finds text inside table cell");

    label("findText handles surrogate pairs, Unicode case expansion, headers, and non-contiguous runs");
    const headerSegments = new Map<string, DocumentSegment>();
    headerSegments.set("h1", {
        id: "h1",
        kind: "header",
        content: [
            {
                kind: "paragraph",
                startIndex: 0,
                endIndex: 7,
                paragraph: {
                    paragraphStyle: {},
                    positionedObjectIds: [],
                    elements: [textRun(0, 7, "HEADER\n")],
                },
            },
        ],
    });
    const unicodeDoc: Document = {
        documentId: "u1",
        title: "Unicode",
        revisionId: "r1",
        suggestionsViewMode: "DEFAULT_FOR_CURRENT_ACCESS",
        commentsViewMode: "COMMENTS_VIEW_MODE_OMITTED",
        tabs: [
            {
                tabProperties: { tabId: "t.0", title: "Main", index: 0, nestingLevel: 0 },
                documentTab: {
                    body: {
                        content: [
                            {
                                kind: "paragraph",
                                startIndex: 1,
                                endIndex: 27,
                                paragraph: {
                                    paragraphStyle: {},
                                    positionedObjectIds: [],
                                    elements: [
                                        // `\u0130` (1 UTF-16 unit) lowercases to `i\u0307` (2 UTF-16 units); `🚀` is 2 UTF-16 units (total 12 units -> [1, 13)).
                                        textRun(1, 13, "\u0130 foo 🚀bar\n"),
                                        {
                                            startIndex: 13,
                                            endIndex: 14,
                                            content: { kind: "inlineObject", inlineObjectId: "img1" },
                                            textStyle: {},
                                            suggestedInsertionIds: [],
                                            suggestedDeletionIds: [],
                                        },
                                        textRun(14, 19, "split"),
                                        {
                                            startIndex: 19,
                                            endIndex: 26,
                                            content: { kind: "textRun", text: "a`b``c\n" },
                                            textStyle: { weightedFontFamily: { fontFamily: "Roboto Mono" } },
                                            suggestedInsertionIds: [],
                                            suggestedDeletionIds: [],
                                        },
                                    ],
                                },
                            },
                            {
                                kind: "paragraph",
                                startIndex: 26,
                                endIndex: 52,
                                paragraph: {
                                    paragraphStyle: {},
                                    positionedObjectIds: [],
                                    elements: [
                                        // Greek final sigma ("ΟΔΟΣ" + "ΟΔΟΣΑ") + astral Deseret capital ("\uD801\uDC00")
                                        // + adjacent "aaaa" + gap recovery "ba" [img] "bab\n" (query "bab" hits gap then recovers)
                                        textRun(26, 47, "ΟΔΟΣ \uD801\uDC00 ΟΔΟΣΑ aaaa ba"),
                                        {
                                            startIndex: 47,
                                            endIndex: 48,
                                            content: { kind: "inlineObject", inlineObjectId: "img2" },
                                            textStyle: {},
                                            suggestedInsertionIds: [],
                                            suggestedDeletionIds: [],
                                        },
                                        textRun(48, 52, "bab\n"),
                                    ],
                                },
                            },
                        ],
                    },
                    segments: headerSegments,
                    documentStyle: {},
                    namedStyles: [],
                    lists: new Map(),
                    namedRanges: new Map(),
                    inlineObjects: new Map(),
                    positionedObjects: new Map(),
                    commentAnchors: new Map(),
                },
                childTabs: [],
            },
        ],
        comments: [],
        suggestions: [],
    };
    const fooCi = findText(unicodeDoc, "FOO", { matchCase: false });
    assert(fooCi.length === 1 && fooCi[0].startIndex === 3 && fooCi[0].endIndex === 6 && fooCi[0].text === "foo", "Unicode case expansion keeps exact indices");
    assert(findText(unicodeDoc, "FOO").length === 0, "default matchCase=true rejects different case");
    assert(findText(unicodeDoc, "").length === 0, "empty query returns no matches");
    const barCi = findText(unicodeDoc, "BAR", { matchCase: false });
    assert(barCi.length === 1 && barCi[0].startIndex === 9 && barCi[0].endIndex === 12 && barCi[0].text === "bar", "surrogate pair emoji preserves UTF-16 offsets");
    const dottedI = findText(unicodeDoc, "\u0130", { matchCase: false });
    assert(dottedI.length === 1 && dottedI[0].startIndex === 1 && dottedI[0].endIndex === 2 && dottedI[0].text === "\u0130", "matches full expanding character");
    const asciiI = findText(unicodeDoc, "i", { matchCase: false });
    assert(asciiI.length === 1 && asciiI[0].startIndex === 17 && asciiI[0].endIndex === 18, "does not partially match inside expanded \\u0130");
    assert(findText(unicodeDoc, "\u0307", { matchCase: false }).length === 0, "does not match trailing combining dot of \\u0130");
    const greekUpper = findText(unicodeDoc, "ΟΔΟΣ", { matchCase: false });
    const greekLower = findText(unicodeDoc, "οδος", { matchCase: false });
    assert(greekUpper.length === 2 && greekUpper[0].startIndex === 26 && greekUpper[1].startIndex === 34, "Greek sigma folds across word-final and non-final contexts");
    assert(greekLower.length === 2 && greekLower[0].startIndex === 26 && greekLower[1].startIndex === 34, "Greek final sigma query matches both ΟΔΟΣ and ΟΔΟΣΑ");
    const greekSigma = findText(unicodeDoc, "Σ", { matchCase: false });
    assert(greekSigma.length === 2 && greekSigma[0].startIndex === 29 && greekSigma[1].startIndex === 37, "single Greek sigma matches both word-final and medial Σ");
    const astralUpper = findText(unicodeDoc, "\uD801\uDC00", { matchCase: false });
    const astralLower = findText(unicodeDoc, "\uD801\uDC28", { matchCase: false });
    assert(astralUpper.length === 1 && astralUpper[0].startIndex === 31 && astralUpper[0].endIndex === 33 && astralUpper[0].text === "\uD801\uDC00", "astral surrogate pair matches uppercase query");
    assert(astralLower.length === 1 && astralLower[0].startIndex === 31 && astralLower[0].endIndex === 33 && astralLower[0].text === "\uD801\uDC00", "astral surrogate pair matches lowercase query");
    assert(findText(unicodeDoc, "\uD801", { matchCase: false }).length === 0, "does not split surrogate pair on lone high surrogate (case-insensitive)");
    assert(findText(unicodeDoc, "\uD801", { matchCase: true }).length === 0, "does not split surrogate pair on lone high surrogate (case-sensitive)");
    assert(findText(unicodeDoc, "\uDC00", { matchCase: true }).length === 0, "does not split surrogate pair on lone low surrogate (case-sensitive)");
    assert(findText(unicodeDoc, "\uDC28", { matchCase: false }).length === 0, "does not split surrogate pair on lone low surrogate (case-insensitive)");
    const adjacentAa = findText(unicodeDoc, "aa");
    assert(adjacentAa.length === 2 && adjacentAa[0].startIndex === 40 && adjacentAa[1].startIndex === 42, "non-overlapping adjacent matches advance cleanly");
    const gapRecovery = findText(unicodeDoc, "bab");
    assert(gapRecovery.length === 1 && gapRecovery[0].startIndex === 48 && gapRecovery[0].endIndex === 51, "recovers contiguous match after overlapping non-contiguous inline gap");
    assert(findText(unicodeDoc, "\nsplit").length === 0, "inline object prevents false cross-element match");
    const headerHits = findText(unicodeDoc, "header", { matchCase: false, includeHeadersFooters: true });
    assert(headerHits.length === 1 && headerHits[0].segmentId === "h1" && headerHits[0].startIndex === 0, "finds text inside header segment");
    assert(toMarkdown(unicodeDoc).includes("```a`b``c```"), "inline code uses CommonMark multi-backtick fence");

    label("validation rejects bad IDs, URLs, colors, ranges, and empty inputs before network");
    assert(failure(() => { getDocument(""); }) === "invalid_document_id", "empty id rejected");
    assert(failure(() => { getDocument("https://"); }) === "invalid_document_id", "malformed URL throws DocsError");
    assert(failure(() => { getDocument("http://docs.google.com/document/d/abc/edit"); }) === "invalid_document_id", "http scheme rejected");
    assert(failure(() => { getDocument("https://docs.google.com:8443/document/d/abc/edit"); }) === "invalid_document_id", "non-default port rejected");
    assert(failure(() => { getDocument("https://docs.google.com/document/d/e/2PACX-1vPublished/pub"); }) === "invalid_document_id", "published /d/e/ URL rejected");
    assert(failure(() => { getDocument("https://docs.google.com/document/u/0/d/e/2PACX-1vPublished/pub"); }) === "invalid_document_id", "published /u/0/d/e/ URL rejected");
    assert(failure(() => { getDocument("https://docs.google.com/document/d/e/"); }) === "invalid_document_id", "trailing /d/e/ URL rejected");
    assert(failure(() => { getDocument("https://docs.google.com/document/d/e//pub"); }) === "invalid_document_id", "empty segment /d/e//pub URL rejected");
    assert(failure(() => { getDocument("https://docs.google.com/document/foo/d/abc/edit"); }) === "invalid_document_id", "non-standard path rejected");
    assert(failure(() => { getDocument("https://evil.example/document/d/abc/edit"); }) === "invalid_document_id", "non-docs URL rejected");
    assert(failure(() => { getDocument("../secret"); }) === "invalid_document_id", "path traversal rejected");
    assert(failure(() => { createDocument("   "); }) === "invalid_input", "blank title rejected");
    assert(failure(() => {
        createDocument("Report", { blocks: [{ kind: "paragraph", content: [{ text: "bad", foregroundColor: "nope" }] }] });
    }) === "invalid_color", "createDocument validates block colors before network");
    assert(failure(() => {
        createDocument("Report", { blocks: [{ kind: "bulletList", items: [{ content: "x", nestingLevel: 9 }] }] });
    }) === "invalid_input", "createDocument validates nestingLevel before network");
    assert(failure(() => {
        createDocument("Report", { blocks: [{ kind: "image", uri: "not-a-url" }] });
    }) === "invalid_input", "createDocument validates image URI with DocsError before network");
    assert(failure(() => {
        createDocument("Report", { blocks: [{ kind: "image", uri: "https://example.com/a.png", widthPt: Number.NaN }] });
    }) === "invalid_input", "NaN image widthPt rejected");
    assert(failure(() => {
        createDocument("Report", { blocks: [{ kind: "table", headers: ["A"], rows: [], pinHeaderRow: true }] });
    }) === "invalid_input", "pinHeaderRow: true with empty rows rejected");
    assert(failure(() => { batchUpdate("doc1", []); }) === "empty_updates", "empty batch rejected");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "insertText", location: { index: 1 }, text: "x" }], { requiredRevisionId: "r1", targetRevisionId: "r2" });
    }) === "invalid_input", "dual revision IDs rejected");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "insertText", location: { index: 1 }, text: "x" }], { tabId: "   " });
    }) === "invalid_input", "whitespace default tabId rejected");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "createHeader" }], { tabId: "   " });
    }) === "invalid_input", "whitespace default tabId rejected on createHeader");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "addDocumentTab", title: "Sub", parentTabId: "   " }]);
    }) === "invalid_input", "whitespace addDocumentTab.parentTabId rejected");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "updateDocumentTabProperties", tabId: "t.0", properties: { parentTabId: "" } }]);
    }) === "invalid_input", "empty properties.parentTabId rejected (use null to clear)");
    assert(failure(() => {
        const comment: InsertCommentUpdate = { kind: "insertComment", range: { startIndex: 1, endIndex: 2 }, content: "note" };
        comment.range.endIndex = 1;
        batchUpdate("doc1", [comment]);
    }) === "invalid_range", "batchUpdate validates the edited comment range");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "replaceAllText", find: "a", replace: "b", tabIds: [] }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "empty tabIds array rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "replaceAllText", find: "a", replace: "b", tabIds: ["   "] }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "blank tabIds entry rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "insertTable", location: { index: 1 }, rows: 0, columns: 2 }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "zero table rows rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "insertTable", location: { index: 1.5 }, rows: 1, columns: 1 }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "fractional location.index rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "insertInlineImage", location: { index: 1 }, uri: "example.com/a.png" }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "malformed image URI in batchUpdate throws DocsError");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "updateTextStyle", range: { startIndex: 5, endIndex: 5 }, style: { bold: true } }];
        batchUpdate("doc1", bad);
    }) === "invalid_range", "empty text style range rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "updateTextStyle", range: { startIndex: 1, endIndex: 5 }, style: {} }];
        batchUpdate("doc1", bad);
    }) === "empty_style_patch", "empty style patch rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "updateTextStyle", range: { startIndex: 1, endIndex: 5 }, style: { fontFamily: null, fontWeight: 700 } }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "fontFamily: null with fontWeight rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "updateTextStyle", range: { startIndex: 1, endIndex: 5 }, style: { fontWeight: 700 } }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "fontWeight without fontFamily rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "updateTextStyle", range: { startIndex: 1, endIndex: 5 }, style: { fontFamily: "   " } }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "whitespace fontFamily rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "updateTextStyle", range: { startIndex: 1, endIndex: 5 }, style: { fontSizePt: Number.POSITIVE_INFINITY } }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "Infinity fontSizePt rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "updateTextStyle", range: { startIndex: 1, endIndex: 5 }, style: { link: { kind: "bookmark", bookmarkId: "b1", tabId: "" } } }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "empty structured link tabId rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "updateTextStyle", range: { startIndex: 1, endIndex: 5 }, style: { foregroundColor: "not-a-color" } }];
        batchUpdate("doc1", bad);
    }) === "invalid_color", "invalid hex color rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "deleteNamedRange", namedRangeId: "   " }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "whitespace deleteNamedRange.namedRangeId rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "deleteNamedRange", namedRangeId: "id1", name: "n1" }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "deleteNamedRange with both id and name rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "replaceNamedRangeContent", text: "x" }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "replaceNamedRangeContent without target rejected");
    assert(failure(() => {
        const bad: DocUpdate[] = [{ kind: "updateTableCellStyle", style: { backgroundColor: "#fff" } }];
        batchUpdate("doc1", bad);
    }) === "invalid_input", "updateTableCellStyle without target rejected");
    assert(failure(() => { appendBlocks("doc1", []); }) === "empty_blocks", "empty blocks rejected");
    assert(failure(() => {
        const badTable: DocBlock[] = [{ kind: "table", headers: ["A", "B"], rows: [["only-one"]] }];
        appendBlocks("doc1", badTable);
    }) === "invalid_input", "mismatched table columns rejected");
    assert(failure(() => {
        insertBlocks("doc1", { index: -1 }, [{ kind: "paragraph", content: "hi" }]);
    }) === "invalid_input", "negative insert index rejected");
    assert(failure(() => {
        insertBlocks("doc1", { index: 0 }, [{ kind: "paragraph", content: "hi" }]);
    }) === "invalid_input", "body insert index 0 rejected");
    assert(failure(() => {
        insertBlocks("doc1", { index: Number.NaN }, [{ kind: "paragraph", content: "hi" }]);
    }) === "invalid_input", "NaN insert index rejected");
    assert(failure(() => { replaceAllText("doc1", []); }) === "empty_updates", "empty replacements rejected");
    assert(failure(() => { replaceAllText("doc1", [{ find: "a", replace: "b" }], { tabIds: [] }); }) === "invalid_input", "empty default tabIds rejected");

    label("getCommentRanges resolves anchor IDs across tabs and comment/suggestion validation rejects bad inputs");
    const anchoredRanges = getCommentRanges(doc, doc.comments[0]);
    assert(anchoredRanges.length === 1 && anchoredRanges[0].startIndex === 24 && anchoredRanges[0].endIndex === 36 && anchoredRanges[0].tabId === "t.0", "getCommentRanges resolves tab-qualified ranges");
    assert(getCommentRanges(doc, "kix.missing").length === 0, "missing anchorId returns empty");
    assert(getCommentRanges(doc, "").length === 0, "empty anchorId returns empty");
    assert(failure(() => {
        getDocument("doc1", { includeComments: true, commentsViewMode: "COMMENTS_VIEW_MODE_OMITTED" });
    }) === "invalid_input", "conflicting includeComments and commentsViewMode rejected");
    assert(failure(() => {
        getDocument("doc1", { includeComments: true, commentsViewMode: "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS" });
    }) === "invalid_input", "includeComments: true conflicts with COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS");
    assert(failure(() => {
        getDocument("doc1", { includeComments: false, commentsViewMode: "COMMENTS_VIEW_MODE_INCLUDED" });
    }) === "invalid_input", "includeComments: false conflicts with COMMENTS_VIEW_MODE_INCLUDED");
    assert(failure(() => {
        getDocument("doc1", { includeComments: false, commentsViewMode: "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS" });
    }) === "invalid_input", "includeComments: false conflicts with COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS");
    assert(failure(() => {
        getDocument("doc1", { commentsViewMode: "COMMENTS_VIEW_MODE_INCLUDED", suggestionsViewMode: "PREVIEW_WITHOUT_SUGGESTIONS" });
    }) === "invalid_input", "COMMENTS_VIEW_MODE_INCLUDED requires SUGGESTIONS_INLINE");
    assert(failure(() => {
        getDocument("doc1", { commentsViewMode: "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS", suggestionsViewMode: "PREVIEW_SUGGESTIONS_ACCEPTED" });
    }) === "invalid_input", "DEFAULT_FOR_CURRENT_ACCESS rejects PREVIEW_SUGGESTIONS_ACCEPTED");
    assert(failure(() => {
        addComment("doc1", { startIndex: 5, endIndex: 5 }, "Empty range");
    }) === "invalid_range", "addComment rejects empty range");
    assert(failure(() => {
        addComment("doc1", { startIndex: 1, endIndex: 5 }, "   ");
    }) === "invalid_input", "addComment rejects blank content");
    assert(failure(() => {
        addComment("doc1", { startIndex: 1, endIndex: 5 }, "🚀".repeat(513));
    }) === "invalid_input", "addComment rejects content over 2048 UTF-8 bytes");
    assert(failure(() => {
        addComment("doc1", { startIndex: 1, endIndex: 5 }, "a".repeat(2045) + "🚀");
    }) === "invalid_input", "addComment rejects 2049 UTF-8 bytes (2045 ASCII + 4-byte emoji)");
    assert(failure(() => {
        addComment("doc1", { startIndex: 1, endIndex: 5 }, "a".repeat(2046) + "\ud800");
    }) === "invalid_input", "addComment counts lone surrogate as 3 UTF-8 bytes (2049 total rejected)");
    assert(failure(() => {
        replyToComment("doc1", "c1", {});
    }) === "invalid_input", "replyToComment requires content or commentAction");
    assert(failure(() => {
        replyToComment("doc1", "c1", { commentAction: "RESOLVE", assigneeEmail: "a@example.com" });
    }) === "invalid_input", "replyToComment rejects assigneeEmail combined with commentAction");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "addCommentReply", commentId: "c1", suggestionId: "s1", content: "hi" }]);
    }) === "invalid_input", "addCommentReply rejects both commentId and suggestionId");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "addCommentReply", suggestionId: "s1", commentAction: "RESOLVE" }]);
    }) === "invalid_input", "addCommentReply rejects commentAction on suggestion thread");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "addCommentReply", suggestionId: "s1", content: "hi", assigneeEmail: "a@example.com" }]);
    }) === "invalid_input", "addCommentReply rejects assigneeEmail on suggestion thread");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "updateCommentPost", postId: "p1", content: "hi" }]);
    }) === "invalid_input", "updateCommentPost requires commentId or suggestionId");
    assert(failure(() => {
        updateCommentPost("doc1", "", "p1", "hi");
    }) === "invalid_input", "updateCommentPost rejects empty commentId");
    assert(failure(() => {
        updateCommentPost("doc1", "c1", "", "hi");
    }) === "invalid_input", "updateCommentPost rejects empty postId");
    assert(failure(() => {
        updateCommentPost("doc1", "c1", "p1", "   ");
    }) === "invalid_input", "updateCommentPost rejects blank content");
    assert(failure(() => {
        updateCommentPost("doc1", "c1", "p1", "a".repeat(2045) + "🚀");
    }) === "invalid_input", "updateCommentPost rejects content over 2048 UTF-8 bytes");
    assert(failure(() => {
        updateCommentPost("doc1", "c1", "p1", "hi", { requiredRevisionId: "r1", targetRevisionId: "r2" });
    }) === "invalid_input", "updateCommentPost rejects both requiredRevisionId and targetRevisionId");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "deleteComment", commentId: "   " }]);
    }) === "invalid_input", "deleteComment rejects blank commentId");
    assert(failure(() => {
        deleteComment("doc1", "");
    }) === "invalid_input", "deleteComment helper rejects empty commentId");
    assert(failure(() => {
        deleteCommentReply("doc1", "  ", "p1");
    }) === "invalid_input", "deleteCommentReply helper rejects blank commentId");
    assert(failure(() => {
        deleteCommentReply("doc1", "c1", "  ");
    }) === "invalid_input", "deleteCommentReply helper rejects blank postId");
    assert(failure(() => {
        batchUpdate("doc1", [{ kind: "acceptSuggestion", suggestionId: "" }]);
    }) === "invalid_input", "acceptSuggestion rejects empty suggestionId");

    label("unbound access token is reported before any HTTP request");
    if (secrets.get("GOOGLE_ACCESS_TOKEN") === undefined) {
        assert(failure(() => { getDocument("1abcDefGhiJkl"); }) === "missing_token", "missing token for raw ID");
        assert(failure(() => { getDocument("https://docs.google.com/document/d/1abcDefGhiJkl/edit?tab=t.0"); }) === "missing_token", "missing token for Docs URL");
    }
}
