// Synchronous, strongly-typed Google Docs API v1 client:
// - Full discriminated-union model of every document component (tabs, body,
//   structural elements, all 11 inline paragraph elements, tables, headers,
//   footers, footnotes, lists, named styles, named ranges, inline and
//   positioned objects, and styles)
// - Full discriminated-union `DocUpdate` surface for `batchUpdate` with
//   automatic Google field-mask derivation, `null` to clear properties,
//   native anchored comments, and suggested edits (`writeMode: "SUGGEST"`)
// - High-level typed `DocBlock` writers (`createDocument`, `appendBlocks`,
//   `insertBlocks`), `replaceAllText`, and comment helpers (`addComment`,
//   `replyToComment`, `updateCommentPost`, `deleteComment`, `deleteCommentReply`)
//   with zero UTF-16 index math
// - Pure in-memory reading and range-finding helpers (`toPlainText`,
//   `toMarkdown`, `extractTables`, `findText`, `getCommentRanges`, `getTab`, `flattenTabs`)

import { get, post, Response } from "submilli:http";
import { encodeComponent, encodeQuery } from "submilli:url";
import secrets from "submilli:secrets";
import { check } from "submilli:security";
import { decodeGoogleError, DocsError, validationError } from "./errors";
import { parseBatchUpdateResult, parseDocument } from "./parse";
import {
    encodeAddCommentReply,
    encodeDeleteComment,
    encodeDeleteCommentReply,
    encodeInsertComment,
    encodeUpdate,
    encodeUpdateCommentPost,
    normalizeDocumentId,
    resolveDocumentViewModes,
    validateWriteMode,
} from "./request";
import { BlockRunner, executeWriteBlocks, validateBlocks } from "./blocks";
import {
    AddCommentOptions,
    BatchUpdateOptions,
    BatchUpdateResult,
    CommentMutationOptions,
    CommentPost,
    CommentThread,
    CreateDocumentOptions,
    DocBlock,
    DocLocation,
    DocRange,
    DocUpdate,
    Document,
    GetDocumentOptions,
    ReplaceAllTextOptions,
    ReplaceTextResult,
    ReplyToCommentInput,
    TextReplacement,
    UpdateReply,
    WriteBlocksOptions,
    WriteBlocksResult,
} from "./types";

export { DocsError } from "./errors";
export { extractTables, findText, flattenTabs, getCommentRanges, getTab, toMarkdown, toPlainText } from "./helpers";
export type {
    AcceptSuggestionUpdate,
    AddCommentOptions,
    AddCommentReplyUpdate,
    AddDocumentTabUpdate,
    Alignment,
    BaselineOffset,
    BatchUpdateOptions,
    BatchUpdateResult,
    Body,
    Bullet,
    BulletGlyphPreset,
    BulletListBlock,
    ChecklistBlock,
    ColorHex,
    ColumnSeparatorStyle,
    ColumnWidthType,
    CommentAction,
    CommentAnchor,
    CommentMutationOptions,
    CommentPost,
    CommentsViewMode,
    CommentThread,
    CommentThreadStatus,
    CommentUpdateState,
    ContentAlignment,
    ContentDirection,
    CreateDocumentOptions,
    CreateFooterUpdate,
    CreateFootnoteUpdate,
    CreateHeaderUpdate,
    CreateNamedRangeUpdate,
    CreateParagraphBulletsUpdate,
    DashStyle,
    DateFormat,
    DeleteCommentReplyUpdate,
    DeleteCommentUpdate,
    DeleteContentRangeUpdate,
    DeleteFooterUpdate,
    DeleteHeaderUpdate,
    DeleteNamedRangeUpdate,
    DeleteParagraphBulletsUpdate,
    DeletePositionedObjectUpdate,
    DeleteSuggestionUpdate,
    DeleteTabUpdate,
    DeleteTableColumnUpdate,
    DeleteTableRowUpdate,
    DocBlock,
    DocLocation,
    DocRange,
    DocUpdate,
    Document,
    DocumentSegment,
    DocumentStyle,
    DocumentStylePatch,
    DocumentTab,
    EmbeddedObject,
    EndOfSegmentLocation,
    ExtractedTable,
    ExtractedTableCell,
    FindTextOptions,
    GetDocumentOptions,
    HeadingBlock,
    ImageBlock,
    ImageReplaceMethod,
    IndexLocation,
    InlineContent,
    InlineObject,
    InsertCommentUpdate,
    InsertDateUpdate,
    InsertInlineImageUpdate,
    InsertPageBreakUpdate,
    InsertPersonUpdate,
    InsertSectionBreakUpdate,
    InsertTableColumnUpdate,
    InsertTableRowUpdate,
    InsertTableUpdate,
    InsertTextUpdate,
    Link,
    LinkInput,
    List,
    ListItem,
    MergeTableCellsUpdate,
    NamedRange,
    NamedStyle,
    NamedStyleType,
    NestingLevel,
    NumberedListBlock,
    PageBreakBlock,
    Paragraph,
    ParagraphBlock,
    ParagraphBlockElement,
    ParagraphBorder,
    ParagraphBorderInput,
    ParagraphElement,
    ParagraphElementContent,
    ParagraphStyle,
    ParagraphStylePatch,
    PinTableHeaderRowsUpdate,
    PlainTextOptions,
    PostAuthor,
    PositionedObject,
    RejectSuggestionUpdate,
    ReplaceAllTextOptions,
    ReplaceAllTextUpdate,
    ReplaceImageUpdate,
    ReplaceNamedRangeContentUpdate,
    ReplaceTextResult,
    ReplyToCommentInput,
    SectionBreak,
    SectionBreakBlock,
    SectionBreakElement,
    SectionColumnProperties,
    SectionStyle,
    SectionStylePatch,
    SectionType,
    SizePt,
    SpacingMode,
    StructuralElement,
    SubtitleBlock,
    SuggestionAction,
    SuggestionResponse,
    SuggestionsViewMode,
    SuggestionThread,
    SuggestionThreadStatus,
    Tab,
    TabFilterOptions,
    TabProperties,
    TabPropertiesPatch,
    TabStop,
    Table,
    TableBlock,
    TableBlockElement,
    TableCell,
    TableCellBorder,
    TableCellBorderInput,
    TableCellLocation,
    TableCellStyle,
    TableCellStylePatch,
    TableColumnProperties,
    TableColumnPropertiesPatch,
    TableOfContents,
    TableOfContentsElement,
    TableOfContentsEntry,
    TableRange,
    TableRow,
    TableRowStyle,
    TableRowStylePatch,
    TableStyle,
    TextMatch,
    TextReplacement,
    TextSpan,
    TextStyle,
    TextStylePatch,
    TimeFormat,
    TitleBlock,
    UnmergeTableCellsUpdate,
    UpdateCommentPostUpdate,
    UpdateDocumentStyleUpdate,
    UpdateDocumentTabPropertiesUpdate,
    UpdateParagraphStyleUpdate,
    UpdateReply,
    UpdateSectionStyleUpdate,
    UpdateTableCellStyleUpdate,
    UpdateTableColumnPropertiesUpdate,
    UpdateTableRowStyleUpdate,
    UpdateTextStyleUpdate,
    WeightedFontFamily,
    WriteBlocksOptions,
    WriteBlocksResult,
    WriteMode,
} from "./types";

const API = "https://docs.googleapis.com/v1/";

/**
 * Fetch a Google Doc with all tabs populated (`includeTabsContent=true`), returning `null` when absent.
 * Accepts either a raw document ID (same as Drive `file.id`) or a `docs.google.com/document/d/<id>/...` URL.
 * Pass `{ includeComments: true }` to populate `doc.comments` (with `comment.ranges` pre-resolved for anchored comments), `doc.suggestions`, and per-tab `commentAnchors`.
 * @param docRef Document ID or Google Docs URL.
 * @param options Optional `suggestionsViewMode`, `commentsViewMode`, or `includeComments`.
 * @returns The parsed `Document`, or `null` when the document does not exist (HTTP 404).
 * @capability submilli/google-docs.getDocument { documentId: string }
 */
export function getDocument(docRef: string, options: Readonly<GetDocumentOptions> = {}): Document | null {
    const documentId = normalizeDocumentId(docRef);
    const modes = resolveDocumentViewModes(options);
    check("submilli/google-docs.getDocument", { documentId: documentId });
    return fetchDocument(documentId, modes.suggestionsViewMode, modes.commentsViewMode);
}

/**
 * Create a new Google Doc, optionally populating it immediately with typed `DocBlock` content.
 * @param title Document title.
 * @param options Optional initial `blocks` to write into the new document.
 * @returns The created `Document` with its `documentId`, `revisionId`, and `tabs`.
 * @capability submilli/google-docs.createDocument {}
 */
export function createDocument(title: string, options: Readonly<CreateDocumentOptions> = {}): Document {
    const cleanTitle = title.trim();
    if (cleanTitle.length === 0) {
        throw validationError("invalid_input", "title cannot be empty");
    }
    const blocks = options.blocks;
    if (blocks !== undefined && blocks.length > 0) {
        validateBlocks(blocks);
    }
    check("submilli/google-docs.createDocument", {});
    const created = parseDocument(parseJson(docsPost("documents", { title: cleanTitle })));
    if (blocks !== undefined && blocks.length > 0) {
        executeWriteBlocks(blockRunner(created.documentId), blocks, { endOfSegment: true }, undefined, undefined);
        return requireDocument(created.documentId);
    }
    return created;
}

/**
 * Apply an atomic batch of strongly-typed `DocUpdate` mutations to a Google Doc.
 * Every style patch automatically computes Google's `fields` mask; pass `null` on a clearable
 * property to clear/reset it. When applying multiple index-based edits in one batch, order them
 * from highest `startIndex` to lowest so earlier edits do not shift later indices.
 * @param docRef Document ID or Google Docs URL.
 * @param updates Non-empty array of typed `DocUpdate` mutations.
 * @param options Optional default `tabId`, `requiredRevisionId`, `targetRevisionId`, or `writeMode` (`"EDIT"` or `"SUGGEST"`).
 * @returns The updated `revisionId`, one typed `UpdateReply` per update sent, plus `commentUpdateState` and `suggestionResponses`.
 * @capability submilli/google-docs.batchUpdate { documentId: string }
 */
export function batchUpdate(
    docRef: string,
    updates: readonly Readonly<DocUpdate>[],
    options: Readonly<BatchUpdateOptions> = {},
): BatchUpdateResult {
    const documentId = normalizeDocumentId(docRef);
    check("submilli/google-docs.batchUpdate", { documentId: documentId });
    return sendBatchUpdate(documentId, updates, options);
}

/**
 * Attach a native anchored comment directly to a UTF-16 range in a Google Doc (highlighted inline in Docs).
 * Pass a `TextMatch` returned by `findText(doc, ...)` directly as `range`.
 * @param docRef Document ID or Google Docs URL.
 * @param range Target UTF-16 range (`{ startIndex, endIndex, tabId?, segmentId? }`).
 * @param content Plain-text comment body (non-empty, at most 2048 UTF-8 bytes).
 * @param options Optional `assigneeEmailAddress` and revision control.
 * @returns The newly created `CommentThread` with its `commentId`, `anchorId`, and `plainTextQuote`.
 * @capability submilli/google-docs.addComment { documentId: string }
 */
export function addComment(
    docRef: string,
    range: Readonly<DocRange>,
    content: string,
    options: Readonly<AddCommentOptions> = {},
): CommentThread {
    const documentId = normalizeDocumentId(docRef);
    check("submilli/google-docs.addComment", { documentId: documentId });
    const first = sendCommentRequest(
        documentId,
        encodeInsertComment(
            { range: range, content: content, assigneeEmailAddress: options.assigneeEmailAddress },
            undefined,
        ),
        options,
    );
    if (first === undefined || first.kind !== "insertComment") {
        throw new DocsError("invalid_response", "Google Docs did not return the created comment thread", 0);
    }
    return first.commentThread;
}

/**
 * Reply to, resolve, reopen, or reassign a native Google Docs comment thread.
 * @param docRef Document ID or Google Docs URL.
 * @param commentId Target comment thread ID (`CommentThread.commentId`).
 * @param input Reply `content`, optional `commentAction` (`"RESOLVE"` or `"REOPEN"`), and/or `assigneeEmail`.
 * @param options Optional revision control (`requiredRevisionId` or `targetRevisionId`).
 * @returns The newly created reply `CommentPost`.
 * @capability submilli/google-docs.replyToComment { documentId: string }
 */
export function replyToComment(
    docRef: string,
    commentId: string,
    input: Readonly<ReplyToCommentInput>,
    options: Readonly<CommentMutationOptions> = {},
): CommentPost {
    const documentId = normalizeDocumentId(docRef);
    check("submilli/google-docs.replyToComment", { documentId: documentId });
    const first = sendCommentRequest(
        documentId,
        encodeAddCommentReply({
            kind: "addCommentReply",
            commentId: commentId,
            content: input.content,
            commentAction: input.commentAction,
            assigneeEmail: input.assigneeEmail,
        }),
        options,
    );
    if (first === undefined || first.kind !== "addCommentReply") {
        throw new DocsError("invalid_response", "Google Docs did not return the created comment reply", 0);
    }
    return first.post;
}

/**
 * Edit the plain-text content of an existing comment post (either the first post via `thread.headPost.postId` or a reply via `reply.postId`).
 * @param docRef Document ID or Google Docs URL.
 * @param commentId Target comment thread ID (`CommentThread.commentId`).
 * @param postId Target post ID (`thread.headPost.postId` for the first post, or `reply.postId` for a reply).
 * @param content Replacement plain-text body (non-empty, at most 2048 UTF-8 bytes).
 * @param options Optional revision control (`requiredRevisionId` or `targetRevisionId`).
 * @capability submilli/google-docs.updateCommentPost { documentId: string }
 */
export function updateCommentPost(
    docRef: string,
    commentId: string,
    postId: string,
    content: string,
    options: Readonly<CommentMutationOptions> = {},
): void {
    const documentId = normalizeDocumentId(docRef);
    check("submilli/google-docs.updateCommentPost", { documentId: documentId });
    sendCommentRequest(
        documentId,
        encodeUpdateCommentPost({ kind: "updateCommentPost", commentId: commentId, postId: postId, content: content }),
        options,
    );
}

/**
 * Delete a native Google Docs comment thread and all of its replies.
 * @param docRef Document ID or Google Docs URL.
 * @param commentId Target comment thread ID (`CommentThread.commentId`).
 * @param options Optional revision control (`requiredRevisionId` or `targetRevisionId`).
 * @capability submilli/google-docs.deleteComment { documentId: string }
 */
export function deleteComment(
    docRef: string,
    commentId: string,
    options: Readonly<CommentMutationOptions> = {},
): void {
    const documentId = normalizeDocumentId(docRef);
    check("submilli/google-docs.deleteComment", { documentId: documentId });
    sendCommentRequest(
        documentId,
        encodeDeleteComment({ kind: "deleteComment", commentId: commentId }),
        options,
    );
}

/**
 * Delete a single reply post from a native Google Docs comment thread.
 * @param docRef Document ID or Google Docs URL.
 * @param commentId Target comment thread ID (`CommentThread.commentId`).
 * @param postId Target reply post ID (`reply.postId`).
 * @param options Optional revision control (`requiredRevisionId` or `targetRevisionId`).
 * @capability submilli/google-docs.deleteCommentReply { documentId: string }
 */
export function deleteCommentReply(
    docRef: string,
    commentId: string,
    postId: string,
    options: Readonly<CommentMutationOptions> = {},
): void {
    const documentId = normalizeDocumentId(docRef);
    check("submilli/google-docs.deleteCommentReply", { documentId: documentId });
    sendCommentRequest(
        documentId,
        encodeDeleteCommentReply({ kind: "deleteCommentReply", commentId: commentId, postId: postId }),
        options,
    );
}

/**
 * Append typed `DocBlock` content (headings, styled paragraphs, lists, tables, images, breaks)
 * to the end of a document tab with zero manual UTF-16 index math.
 * @param docRef Document ID or Google Docs URL.
 * @param blocks Non-empty array of `DocBlock` items to append.
 * @param options Optional `tabId` and `requiredRevisionId`.
 * @returns The document ID, final `revisionId`, and total request count sent.
 * @capability submilli/google-docs.appendBlocks { documentId: string }
 */
export function appendBlocks(
    docRef: string,
    blocks: readonly Readonly<DocBlock>[],
    options: Readonly<WriteBlocksOptions> = {},
): WriteBlocksResult {
    const documentId = normalizeDocumentId(docRef);
    check("submilli/google-docs.appendBlocks", { documentId: documentId });
    return executeWriteBlocks(
        blockRunner(documentId),
        blocks,
        { endOfSegment: true, tabId: options.tabId },
        options.tabId,
        options.requiredRevisionId,
    );
}

/**
 * Insert typed `DocBlock` content at a specific index or end of a segment (body, header, footer, footnote)
 * with zero manual UTF-16 index math.
 * @param docRef Document ID or Google Docs URL.
 * @param location Target insertion index or `{ endOfSegment: true }` location.
 * @param blocks Non-empty array of `DocBlock` items to insert.
 * @param options Optional default `tabId` and `requiredRevisionId`.
 * @returns The document ID, final `revisionId`, and total request count sent.
 * @capability submilli/google-docs.insertBlocks { documentId: string }
 */
export function insertBlocks(
    docRef: string,
    location: Readonly<DocLocation>,
    blocks: readonly Readonly<DocBlock>[],
    options: Readonly<WriteBlocksOptions> = {},
): WriteBlocksResult {
    const documentId = normalizeDocumentId(docRef);
    check("submilli/google-docs.insertBlocks", { documentId: documentId });
    return executeWriteBlocks(
        blockRunner(documentId),
        blocks,
        location,
        options.tabId,
        options.requiredRevisionId,
    );
}

/**
 * Replace one or more text patterns across a document (or selected tabs) in a single atomic batch.
 * Ideal for filling template placeholders such as `{{customer}}` and `{{date}}`.
 * @param docRef Document ID or Google Docs URL.
 * @param replacements Non-empty array of `{ find, replace, matchCase?, tabIds? }` rules.
 * @param options Optional default `tabIds` and `requiredRevisionId`.
 * @returns Updated `revisionId`, total replacements made, and per-rule counts.
 * @capability submilli/google-docs.replaceAllText { documentId: string }
 */
export function replaceAllText(
    docRef: string,
    replacements: readonly Readonly<TextReplacement>[],
    options: Readonly<ReplaceAllTextOptions> = {},
): ReplaceTextResult {
    const documentId = normalizeDocumentId(docRef);
    check("submilli/google-docs.replaceAllText", { documentId: documentId });
    const defaultTabIds = options.tabIds;
    const updates: DocUpdate[] = [];
    for (const rule of replacements) {
        const ruleTabIds = rule.tabIds;
        updates.push({
            kind: "replaceAllText",
            find: rule.find,
            replace: rule.replace,
            matchCase: rule.matchCase,
            tabIds: ruleTabIds !== undefined ? ruleTabIds : defaultTabIds,
        });
    }
    if (updates.length === 0) {
        throw validationError("empty_updates", "replacements cannot be empty");
    }
    const res = sendBatchUpdate(documentId, updates, { requiredRevisionId: options.requiredRevisionId });
    const occurrencesByRule: number[] = [];
    let total = 0;
    for (const reply of res.replies) {
        const count = reply.kind === "replaceAllText" ? reply.occurrencesChanged : 0;
        occurrencesByRule.push(count);
        total += count;
    }
    return {
        documentId: res.documentId || documentId,
        revisionId: res.revisionId,
        totalOccurrencesChanged: total,
        occurrencesByRule: occurrencesByRule,
    };
}

// ---------------------------------------------------------------------------
// Internal HTTP & batch helpers
// ---------------------------------------------------------------------------

function blockRunner(documentId: string): BlockRunner {
    return {
        readDoc: () => requireDocument(documentId),
        sendBatch: (updates, tabId, reqRev) => sendBatchUpdate(documentId, updates, { tabId: tabId, requiredRevisionId: reqRev }),
    };
}

// Top-level comment helpers encode directly and call `postBatchUpdate` rather than `sendBatchUpdate`
// so each helper stays out of the full `encodeUpdate` call graph for compiler authority analysis.
function sendCommentRequest(
    documentId: string,
    request: Record<string, unknown>,
    options: Readonly<CommentMutationOptions>,
): UpdateReply | undefined {
    const res = postBatchUpdate(documentId, [request], {
        requiredRevisionId: options.requiredRevisionId,
        targetRevisionId: options.targetRevisionId,
    });
    if (res.commentUpdateState === "ALL_FAILED_UNKNOWN_REASON") {
        throw new DocsError("comment_failed", "Google Docs reported that comment updates failed", 0);
    }
    return res.replies.length > 0 ? res.replies[0] : undefined;
}

function sendBatchUpdate(
    documentId: string,
    updates: readonly Readonly<DocUpdate>[],
    options: Readonly<BatchUpdateOptions>,
): BatchUpdateResult {
    if (updates.length === 0) {
        throw validationError("empty_updates", "updates cannot be empty");
    }
    const requests: Record<string, unknown>[] = [];
    for (const update of updates) {
        requests.push(encodeUpdate(update, options.tabId));
    }
    return postBatchUpdate(documentId, requests, options);
}

function postBatchUpdate(
    documentId: string,
    requests: Record<string, unknown>[],
    options: Readonly<BatchUpdateOptions>,
): BatchUpdateResult {
    const requiredRevisionId = options.requiredRevisionId;
    const targetRevisionId = options.targetRevisionId;
    if (requiredRevisionId !== undefined && targetRevisionId !== undefined) {
        throw validationError("invalid_input", "Specify at most one of requiredRevisionId or targetRevisionId");
    }
    const writeMode = options.writeMode !== undefined ? validateWriteMode(options.writeMode) : undefined;
    const payload: Record<string, unknown> = { requests: requests };
    const writeControl: Record<string, unknown> = {};
    let hasWriteControl = false;
    if (requiredRevisionId !== undefined && requiredRevisionId.length > 0) {
        writeControl["requiredRevisionId"] = requiredRevisionId;
        hasWriteControl = true;
    } else if (targetRevisionId !== undefined && targetRevisionId.length > 0) {
        writeControl["targetRevisionId"] = targetRevisionId;
        hasWriteControl = true;
    }
    if (writeMode !== undefined) {
        writeControl["writeMode"] = writeMode;
        hasWriteControl = true;
    }
    if (hasWriteControl) {
        payload["writeControl"] = writeControl;
    }
    const response = docsPost("documents/" + encodeComponent(documentId) + ":batchUpdate", payload);
    return parseBatchUpdateResult(parseJson(response));
}

function requireDocument(documentId: string): Document {
    const doc = fetchDocument(documentId, undefined, undefined);
    if (doc === null) {
        throw new DocsError("not_found", "Google Doc not found: " + documentId, 404);
    }
    return doc;
}

function fetchDocument(
    documentId: string,
    suggestionsMode: string | undefined,
    commentsMode: string | undefined,
): Document | null {
    const query = new Map<string, string>();
    query.set("includeTabsContent", "true");
    if (suggestionsMode !== undefined) query.set("suggestionsViewMode", suggestionsMode);
    if (commentsMode !== undefined) query.set("commentsViewMode", commentsMode);
    const response = docsRawGet("documents/" + encodeComponent(documentId), query);
    if (response.status === 404) return null;
    return parseDocument(parseJson(requireOk(response)));
}

function docsRawGet(path: string, query: Map<string, string>): Response {
    const encoded = encodeQuery(query);
    return get(API + path + (encoded.length > 0 ? "?" + encoded : ""), authHeaders());
}

function docsPost(path: string, payload: Record<string, unknown>): Response {
    return requireOk(post(API + path, payload, authHeaders()));
}

function authHeaders(): Map<string, string> {
    const token = secrets.get("GOOGLE_ACCESS_TOKEN");
    if (token === undefined) {
        throw new DocsError("missing_token", "GOOGLE_ACCESS_TOKEN is not bound", 0);
    }
    const headers = new Map<string, string>();
    headers.set("Authorization", "Bearer " + token);
    headers.set("Accept", "application/json");
    return headers;
}

function requireOk(response: Response): Response {
    if (response.ok) return response;
    throw decodeGoogleError(response);
}

function parseJson(response: Response): unknown {
    if (response.body.length === 0) return {};
    try {
        return JSON.parse(response.body);
    } catch (_err) {
        throw new DocsError("invalid_response", "Google Docs returned non-JSON body", response.status);
    }
}
