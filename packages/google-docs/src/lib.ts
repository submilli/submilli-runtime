// Synchronous, strongly-typed Google Docs API v1 client:
// - Full discriminated-union model of every document component (tabs, body,
//   structural elements, all 11 inline paragraph elements, tables, headers,
//   footers, footnotes, lists, named styles, named ranges, inline and
//   positioned objects, and styles)
// - Full discriminated-union `DocUpdate` surface for `batchUpdate` with
//   automatic Google field-mask derivation and `null` to clear properties
// - High-level typed `DocBlock` writers (`createDocument`, `appendBlocks`,
//   `insertBlocks`) and `replaceAllText` with zero UTF-16 index math
// - Pure in-memory reading and range-finding helpers (`toPlainText`,
//   `toMarkdown`, `extractTables`, `findText`, `getTab`, `flattenTabs`)

import { get, post, Response } from "submilli:http";
import { encodeComponent, encodeQuery } from "submilli:url";
import secrets from "submilli:secrets";
import { check } from "submilli:security";
import { decodeGoogleError, DocsError, validationError } from "./errors";
import { parseBatchUpdateResult, parseDocument } from "./parse";
import { encodeUpdate, normalizeDocumentId, validateSuggestionsViewMode } from "./request";
import { BlockRunner, executeWriteBlocks, validateBlocks } from "./blocks";
import {
    BatchUpdateOptions,
    BatchUpdateResult,
    CreateDocumentOptions,
    DocBlock,
    DocLocation,
    DocUpdate,
    Document,
    GetDocumentOptions,
    ReplaceAllTextOptions,
    ReplaceTextResult,
    TextReplacement,
    WriteBlocksOptions,
    WriteBlocksResult,
} from "./types";

export { DocsError } from "./errors";
export { extractTables, findText, flattenTabs, getTab, toMarkdown, toPlainText } from "./helpers";
export type {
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
    DeleteContentRangeUpdate,
    DeleteFooterUpdate,
    DeleteHeaderUpdate,
    DeleteNamedRangeUpdate,
    DeleteParagraphBulletsUpdate,
    DeletePositionedObjectUpdate,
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
    PositionedObject,
    ReplaceAllTextOptions,
    ReplaceAllTextUpdate,
    ReplaceImageUpdate,
    ReplaceNamedRangeContentUpdate,
    ReplaceTextResult,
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
    SuggestionsViewMode,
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
} from "./types";

const API = "https://docs.googleapis.com/v1/";

/**
 * Fetch a Google Doc with all tabs populated (`includeTabsContent=true`), returning `null` when absent.
 * Accepts either a raw document ID (same as Drive `file.id`) or a `docs.google.com/document/d/<id>/...` URL.
 * @param docRef Document ID or Google Docs URL.
 * @param options Optional `suggestionsViewMode`.
 * @returns The parsed `Document`, or `null` when the document does not exist (HTTP 404).
 * @capability submilli/google-docs.getDocument { documentId: string }
 */
export function getDocument(docRef: string, options: GetDocumentOptions = {}): Document | null {
    const documentId = normalizeDocumentId(docRef);
    const mode = options.suggestionsViewMode !== undefined
        ? validateSuggestionsViewMode(options.suggestionsViewMode)
        : undefined;
    check("submilli/google-docs.getDocument", { documentId: documentId });
    return fetchDocument(documentId, mode);
}

/**
 * Create a new Google Doc, optionally populating it immediately with typed `DocBlock` content.
 * @param title Document title.
 * @param options Optional initial `blocks` to write into the new document.
 * @returns The created `Document` with its `documentId`, `revisionId`, and `tabs`.
 * @capability submilli/google-docs.createDocument {}
 */
export function createDocument(title: string, options: CreateDocumentOptions = {}): Document {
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
 * @param options Optional default `tabId`, `requiredRevisionId`, or `targetRevisionId`.
 * @returns The updated `revisionId` and one typed `UpdateReply` per update sent.
 * @capability submilli/google-docs.batchUpdate { documentId: string }
 */
export function batchUpdate(
    docRef: string,
    updates: DocUpdate[],
    options: BatchUpdateOptions = {},
): BatchUpdateResult {
    const documentId = normalizeDocumentId(docRef);
    check("submilli/google-docs.batchUpdate", { documentId: documentId });
    const requiredRevisionId = options.requiredRevisionId;
    const targetRevisionId = options.targetRevisionId;
    if (requiredRevisionId !== undefined && targetRevisionId !== undefined) {
        throw validationError("invalid_input", "Specify at most one of requiredRevisionId or targetRevisionId");
    }
    return sendBatchUpdate(documentId, updates, options.tabId, requiredRevisionId, targetRevisionId);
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
    blocks: DocBlock[],
    options: WriteBlocksOptions = {},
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
    location: DocLocation,
    blocks: DocBlock[],
    options: WriteBlocksOptions = {},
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
    replacements: TextReplacement[],
    options: ReplaceAllTextOptions = {},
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
    const res = sendBatchUpdate(documentId, updates, undefined, options.requiredRevisionId, undefined);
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
        sendBatch: (updates, tabId, reqRev) => sendBatchUpdate(documentId, updates, tabId, reqRev, undefined),
    };
}

function sendBatchUpdate(
    documentId: string,
    updates: DocUpdate[],
    defaultTabId: string | undefined,
    requiredRevisionId: string | undefined,
    targetRevisionId: string | undefined,
): BatchUpdateResult {
    if (updates.length === 0) {
        throw validationError("empty_updates", "updates cannot be empty");
    }
    const requests: Record<string, unknown>[] = [];
    for (const update of updates) {
        requests.push(encodeUpdate(update, defaultTabId));
    }
    const payload: Record<string, unknown> = { requests: requests };
    if (requiredRevisionId !== undefined && requiredRevisionId.length > 0) {
        payload["writeControl"] = { requiredRevisionId: requiredRevisionId };
    } else if (targetRevisionId !== undefined && targetRevisionId.length > 0) {
        payload["writeControl"] = { targetRevisionId: targetRevisionId };
    }
    const response = docsPost("documents/" + encodeComponent(documentId) + ":batchUpdate", payload);
    return parseBatchUpdateResult(parseJson(response));
}

function requireDocument(documentId: string): Document {
    const doc = fetchDocument(documentId, undefined);
    if (doc === null) {
        throw new DocsError("not_found", "Google Doc not found: " + documentId, 404);
    }
    return doc;
}

function fetchDocument(documentId: string, mode: string | undefined): Document | null {
    const query = new Map<string, string>();
    query.set("includeTabsContent", "true");
    if (mode !== undefined) query.set("suggestionsViewMode", mode);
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
