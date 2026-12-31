import { URL, parse } from "submilli:url";
import { validationError } from "./errors";
import {
    AddCommentReplyUpdate,
    ColorHex,
    CommentAction,
    CommentsViewMode,
    DeleteCommentReplyUpdate,
    DeleteCommentUpdate,
    DocLocation,
    DocRange,
    DocUpdate,
    DocumentStylePatch,
    GetDocumentOptions,
    IndexLocation,
    LinkInput,
    ParagraphBorderInput,
    ParagraphStylePatch,
    SectionStylePatch,
    SizePt,
    SuggestionsViewMode,
    TabPropertiesPatch,
    TableCellBorderInput,
    TableCellLocation,
    TableCellStylePatch,
    TableColumnPropertiesPatch,
    TableRange,
    TableRowStylePatch,
    TextStylePatch,
    UpdateCommentPostUpdate,
    WriteMode,
} from "./types";

const DOC_ID_PATTERN = /^[A-Za-z0-9_-]{1,256}$/;
const DIGITS_PATTERN = /^[0-9]+$/;
const HEX_SHORT = /^#[0-9A-Fa-f]{3}$/;
const HEX_LONG = /^#[0-9A-Fa-f]{6}$/;
const MAX_COMMENT_UTF8_BYTES = 2048;

const VALID_SUGGESTIONS_MODES = [
    "DEFAULT_FOR_CURRENT_ACCESS",
    "SUGGESTIONS_INLINE",
    "PREVIEW_SUGGESTIONS_ACCEPTED",
    "PREVIEW_WITHOUT_SUGGESTIONS",
];

const VALID_COMMENTS_MODES = [
    "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS",
    "COMMENTS_VIEW_MODE_OMITTED",
    "COMMENTS_VIEW_MODE_INCLUDED",
];

const VALID_WRITE_MODES = ["EDIT", "SUGGEST"];
const VALID_COMMENT_ACTIONS = ["RESOLVE", "REOPEN"];

// ---------------------------------------------------------------------------
// Public entry points (helpers below callers)
// ---------------------------------------------------------------------------

// Normalize either a raw Google Docs ID or a `docs.google.com/document/d/<id>/...` URL
// into the canonical document ID.
export function normalizeDocumentId(docRef: string): string {
    const trimmed = docRef.trim();
    if (trimmed.length === 0) {
        throw validationError("invalid_document_id", "documentId cannot be empty");
    }
    const lower = trimmed.toLowerCase();
    if (lower.startsWith("https://") || lower.startsWith("http://")) {
        const parsed = parseUrlOrThrow(trimmed, "invalid_document_id", "Malformed Google Docs URL: " + JSON.stringify(docRef));
        if (parsed.protocol !== "https" || parsed.host !== "docs.google.com" || parsed.port !== undefined) {
            throw validationError("invalid_document_id", "Expected an https://docs.google.com document URL, got " + JSON.stringify(docRef));
        }
        const docId = extractDocsPathId(parsed.path);
        if (docId === null) {
            throw validationError("invalid_document_id", "Could not extract a valid Google Docs ID from URL " + JSON.stringify(docRef));
        }
        return docId;
    }
    if (!DOC_ID_PATTERN.test(trimmed)) {
        throw validationError("invalid_document_id", "Invalid Google Docs document ID: " + JSON.stringify(docRef));
    }
    return trimmed;
}

export interface ResolvedDocumentViewModes {
    suggestionsViewMode?: SuggestionsViewMode;
    commentsViewMode?: CommentsViewMode;
}

export function resolveDocumentViewModes(options: Readonly<GetDocumentOptions>): ResolvedDocumentViewModes {
    let suggestionsViewMode = options.suggestionsViewMode !== undefined
        ? validateSuggestionsViewMode(options.suggestionsViewMode)
        : undefined;
    let commentsViewMode = options.commentsViewMode !== undefined
        ? validateCommentsViewMode(options.commentsViewMode)
        : undefined;
    if (options.includeComments === true) {
        if (commentsViewMode !== undefined && commentsViewMode !== "COMMENTS_VIEW_MODE_INCLUDED") {
            throw validationError("invalid_input", "includeComments: true conflicts with commentsViewMode: " + commentsViewMode);
        }
        commentsViewMode = "COMMENTS_VIEW_MODE_INCLUDED";
    } else if (options.includeComments === false) {
        if (commentsViewMode !== undefined && commentsViewMode !== "COMMENTS_VIEW_MODE_OMITTED") {
            throw validationError("invalid_input", "includeComments: false conflicts with commentsViewMode: " + commentsViewMode);
        }
    }
    if (commentsViewMode === "COMMENTS_VIEW_MODE_INCLUDED") {
        if (suggestionsViewMode === undefined) {
            suggestionsViewMode = "SUGGESTIONS_INLINE";
        } else if (suggestionsViewMode !== "SUGGESTIONS_INLINE") {
            throw validationError(
                "invalid_input",
                "commentsViewMode: COMMENTS_VIEW_MODE_INCLUDED requires suggestionsViewMode: SUGGESTIONS_INLINE",
            );
        }
    } else if (commentsViewMode === "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS") {
        if (suggestionsViewMode === "PREVIEW_WITHOUT_SUGGESTIONS" || suggestionsViewMode === "PREVIEW_SUGGESTIONS_ACCEPTED") {
            throw validationError(
                "invalid_input",
                "commentsViewMode: COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS cannot be combined with suggestionsViewMode: " + suggestionsViewMode,
            );
        }
    }
    return {
        suggestionsViewMode: suggestionsViewMode,
        commentsViewMode: commentsViewMode,
    };
}

export function validateWriteMode(mode: WriteMode): WriteMode {
    if (!VALID_WRITE_MODES.includes(mode)) {
        throw validationError("invalid_input", "Unsupported writeMode: " + JSON.stringify(mode));
    }
    return mode;
}

export function validateColorHex(input: ColorHex, label: string): void {
    optionalColorApi(input, label);
}

export function validateImageUri(uri: string): void {
    requireImageUri(uri);
}

export function validateFinitePt(value: number, label: string): void {
    requireFinite(value, label);
}

export function validateTextStylePatch(style: TextStylePatch): void {
    encodeTextStylePatch(style);
}

export function validateParagraphStylePatch(style: ParagraphStylePatch): void {
    encodeParagraphStylePatch(style);
}

// Complete `DocUpdate` -> Google Docs API `Request` encoder (split by category
// so each WasmGC function stays small and well within local limits).
export function encodeUpdate(update: Readonly<DocUpdate>, defaultTabId: string | undefined): Record<string, unknown> {
    const text = encodeTextUpdate(update, defaultTabId);
    if (text !== null) return text;
    const layout = encodeLayoutAndMediaUpdate(update, defaultTabId);
    if (layout !== null) return layout;
    const table = encodeTableUpdate(update, defaultTabId);
    if (table !== null) return table;
    const seg = encodeSegmentAndRangeUpdate(update, defaultTabId);
    if (seg !== null) return seg;
    const tab = encodeChipAndTabUpdate(update, defaultTabId);
    if (tab !== null) return tab;
    const commentOrSuggestion = encodeCommentAndSuggestionUpdate(update, defaultTabId);
    if (commentOrSuggestion !== null) return commentOrSuggestion;
    throw validationError("invalid_input", "Unsupported DocUpdate kind");
}

// ---------------------------------------------------------------------------
// Category encoders
// ---------------------------------------------------------------------------

function encodeTextUpdate(update: Readonly<DocUpdate>, defaultTabId: string | undefined): Record<string, unknown> | null {
    if (update.kind === "insertText") {
        const payload: Record<string, unknown> = { text: update.text };
        applyLocationTarget(payload, update.location, defaultTabId);
        return { insertText: payload };
    }
    if (update.kind === "deleteContentRange") {
        return { deleteContentRange: { range: rangeApi(update.range, defaultTabId, false) } };
    }
    if (update.kind === "replaceAllText") {
        if (update.find.length === 0) {
            throw validationError("invalid_input", "replaceAllText.find cannot be empty");
        }
        const payload: Record<string, unknown> = {
            containsText: { text: update.find, matchCase: update.matchCase === true },
            replaceText: update.replace,
        };
        applyTabsCriteria(payload, update.tabIds, defaultTabId);
        return { replaceAllText: payload };
    }
    if (update.kind === "updateTextStyle") {
        const encoded = encodeTextStylePatch(update.style);
        return {
            updateTextStyle: {
                range: rangeApi(update.range, defaultTabId, false),
                textStyle: encoded.body,
                fields: requireNonEmptyMask(encoded.fields, "updateTextStyle.style"),
            },
        };
    }
    if (update.kind === "updateParagraphStyle") {
        const encoded = encodeParagraphStylePatch(update.style);
        return {
            updateParagraphStyle: {
                range: rangeApi(update.range, defaultTabId, true),
                paragraphStyle: encoded.body,
                fields: requireNonEmptyMask(encoded.fields, "updateParagraphStyle.style"),
            },
        };
    }
    if (update.kind === "createParagraphBullets") {
        return {
            createParagraphBullets: {
                range: rangeApi(update.range, defaultTabId, true),
                bulletPreset: update.bulletPreset,
            },
        };
    }
    if (update.kind === "deleteParagraphBullets") {
        return {
            deleteParagraphBullets: {
                range: rangeApi(update.range, defaultTabId, true),
            },
        };
    }
    return null;
}

function encodeLayoutAndMediaUpdate(update: Readonly<DocUpdate>, defaultTabId: string | undefined): Record<string, unknown> | null {
    if (update.kind === "updateSectionStyle") {
        const encoded = encodeSectionStylePatch(update.style);
        return {
            updateSectionStyle: {
                range: rangeApi(update.range, defaultTabId, true),
                sectionStyle: encoded.body,
                fields: requireNonEmptyMask(encoded.fields, "updateSectionStyle.style"),
            },
        };
    }
    if (update.kind === "updateDocumentStyle") {
        const encoded = encodeDocumentStylePatch(update.style);
        const payload: Record<string, unknown> = {
            documentStyle: encoded.body,
            fields: requireNonEmptyMask(encoded.fields, "updateDocumentStyle.style"),
        };
        applyTabId(payload, update.tabId, defaultTabId);
        return { updateDocumentStyle: payload };
    }
    if (update.kind === "insertPageBreak") {
        const payload: Record<string, unknown> = {};
        applyLocationTarget(payload, update.location, defaultTabId);
        return { insertPageBreak: payload };
    }
    if (update.kind === "insertSectionBreak") {
        const payload: Record<string, unknown> = { sectionType: update.sectionType };
        applyLocationTarget(payload, update.location, defaultTabId);
        return { insertSectionBreak: payload };
    }
    if (update.kind === "insertInlineImage") {
        const payload: Record<string, unknown> = { uri: requireImageUri(update.uri) };
        applyLocationTarget(payload, update.location, defaultTabId);
        if (update.widthPt !== undefined || update.heightPt !== undefined) {
            payload["objectSize"] = sizePtApi({ widthPt: update.widthPt, heightPt: update.heightPt });
        }
        return { insertInlineImage: payload };
    }
    if (update.kind === "replaceImage") {
        const payload: Record<string, unknown> = {
            imageObjectId: requireNonEmpty(update.imageObjectId, "replaceImage.imageObjectId"),
            uri: requireImageUri(update.uri),
        };
        if (update.imageReplaceMethod !== undefined) payload["imageReplaceMethod"] = update.imageReplaceMethod;
        applyTabId(payload, update.tabId, defaultTabId);
        return { replaceImage: payload };
    }
    if (update.kind === "deletePositionedObject") {
        const payload: Record<string, unknown> = {
            objectId: requireNonEmpty(update.objectId, "deletePositionedObject.objectId"),
        };
        applyTabId(payload, update.tabId, defaultTabId);
        return { deletePositionedObject: payload };
    }
    return null;
}

function encodeTableUpdate(update: Readonly<DocUpdate>, defaultTabId: string | undefined): Record<string, unknown> | null {
    if (update.kind === "insertTable") {
        const payload: Record<string, unknown> = {
            rows: requirePosInt(update.rows, "insertTable.rows"),
            columns: requirePosInt(update.columns, "insertTable.columns"),
        };
        applyLocationTarget(payload, update.location, defaultTabId);
        return { insertTable: payload };
    }
    if (update.kind === "insertTableRow") {
        return {
            insertTableRow: {
                tableCellLocation: tableCellLocationApi(update.tableCellLocation, defaultTabId),
                insertBelow: update.insertBelow,
            },
        };
    }
    if (update.kind === "insertTableColumn") {
        return {
            insertTableColumn: {
                tableCellLocation: tableCellLocationApi(update.tableCellLocation, defaultTabId),
                insertRight: update.insertRight,
            },
        };
    }
    if (update.kind === "deleteTableRow") {
        return {
            deleteTableRow: {
                tableCellLocation: tableCellLocationApi(update.tableCellLocation, defaultTabId),
            },
        };
    }
    if (update.kind === "deleteTableColumn") {
        return {
            deleteTableColumn: {
                tableCellLocation: tableCellLocationApi(update.tableCellLocation, defaultTabId),
            },
        };
    }
    if (update.kind === "updateTableCellStyle") {
        const hasRange = update.tableRange !== undefined;
        const hasStart = update.tableStartLocation !== undefined;
        if (hasRange === hasStart) {
            throw validationError(
                "invalid_input",
                "updateTableCellStyle requires exactly one of tableRange or tableStartLocation",
            );
        }
        const encoded = encodeTableCellStylePatch(update.style);
        const payload: Record<string, unknown> = {
            tableCellStyle: encoded.body,
            fields: requireNonEmptyMask(encoded.fields, "updateTableCellStyle.style"),
        };
        if (update.tableRange !== undefined) {
            payload["tableRange"] = tableRangeApi(update.tableRange, defaultTabId);
        } else if (update.tableStartLocation !== undefined) {
            payload["tableStartLocation"] = indexLocationApi(update.tableStartLocation, defaultTabId);
        }
        return { updateTableCellStyle: payload };
    }
    if (update.kind === "updateTableRowStyle") {
        const encoded = encodeTableRowStylePatch(update.style);
        const payload: Record<string, unknown> = {
            tableStartLocation: indexLocationApi(update.tableStartLocation, defaultTabId),
            tableRowStyle: encoded.body,
            fields: requireNonEmptyMask(encoded.fields, "updateTableRowStyle.style"),
        };
        if (update.rowIndices !== undefined && update.rowIndices.length > 0) {
            const indices: number[] = [];
            for (const idx of update.rowIndices) indices.push(requireNonNegInt(idx, "rowIndices"));
            payload["rowIndices"] = indices;
        }
        return { updateTableRowStyle: payload };
    }
    if (update.kind === "updateTableColumnProperties") {
        const encoded = encodeTableColumnPropertiesPatch(update.properties);
        const payload: Record<string, unknown> = {
            tableStartLocation: indexLocationApi(update.tableStartLocation, defaultTabId),
            tableColumnProperties: encoded.body,
            fields: requireNonEmptyMask(encoded.fields, "updateTableColumnProperties.properties"),
        };
        if (update.columnIndices !== undefined && update.columnIndices.length > 0) {
            const indices: number[] = [];
            for (const idx of update.columnIndices) indices.push(requireNonNegInt(idx, "columnIndices"));
            payload["columnIndices"] = indices;
        }
        return { updateTableColumnProperties: payload };
    }
    if (update.kind === "mergeTableCells") {
        return { mergeTableCells: { tableRange: tableRangeApi(update.tableRange, defaultTabId) } };
    }
    if (update.kind === "unmergeTableCells") {
        return { unmergeTableCells: { tableRange: tableRangeApi(update.tableRange, defaultTabId) } };
    }
    if (update.kind === "pinTableHeaderRows") {
        return {
            pinTableHeaderRows: {
                tableStartLocation: indexLocationApi(update.tableStartLocation, defaultTabId),
                pinnedHeaderRowsCount: requireNonNegInt(update.pinnedHeaderRowsCount, "pinTableHeaderRows.pinnedHeaderRowsCount"),
            },
        };
    }
    return null;
}

function encodeSegmentAndRangeUpdate(update: Readonly<DocUpdate>, defaultTabId: string | undefined): Record<string, unknown> | null {
    if (update.kind === "createHeader") {
        const payload: Record<string, unknown> = { type: update.type ?? "DEFAULT" };
        if (update.sectionBreakLocation !== undefined) {
            payload["sectionBreakLocation"] = indexLocationApi(update.sectionBreakLocation, defaultTabId);
        } else if (defaultTabId !== undefined && defaultTabId.length > 0) {
            payload["sectionBreakLocation"] = indexLocationApi({ index: 0 }, defaultTabId);
        }
        return { createHeader: payload };
    }
    if (update.kind === "deleteHeader") {
        const payload: Record<string, unknown> = { headerId: requireNonEmpty(update.headerId, "deleteHeader.headerId") };
        applyTabId(payload, update.tabId, defaultTabId);
        return { deleteHeader: payload };
    }
    if (update.kind === "createFooter") {
        const payload: Record<string, unknown> = { type: update.type ?? "DEFAULT" };
        if (update.sectionBreakLocation !== undefined) {
            payload["sectionBreakLocation"] = indexLocationApi(update.sectionBreakLocation, defaultTabId);
        } else if (defaultTabId !== undefined && defaultTabId.length > 0) {
            payload["sectionBreakLocation"] = indexLocationApi({ index: 0 }, defaultTabId);
        }
        return { createFooter: payload };
    }
    if (update.kind === "deleteFooter") {
        const payload: Record<string, unknown> = { footerId: requireNonEmpty(update.footerId, "deleteFooter.footerId") };
        applyTabId(payload, update.tabId, defaultTabId);
        return { deleteFooter: payload };
    }
    if (update.kind === "createFootnote") {
        const payload: Record<string, unknown> = {};
        applyLocationTarget(payload, update.location, defaultTabId);
        return { createFootnote: payload };
    }
    if (update.kind === "createNamedRange") {
        return {
            createNamedRange: {
                name: requireNonEmpty(update.name, "createNamedRange.name"),
                range: rangeApi(update.range, defaultTabId, false),
            },
        };
    }
    if (update.kind === "deleteNamedRange") {
        const hasId = update.namedRangeId !== undefined;
        const hasName = update.name !== undefined;
        if (hasId === hasName) {
            throw validationError("invalid_input", "deleteNamedRange requires exactly one of namedRangeId or name");
        }
        const payload: Record<string, unknown> = {};
        if (update.namedRangeId !== undefined) {
            payload["namedRangeId"] = requireNonEmpty(update.namedRangeId, "deleteNamedRange.namedRangeId");
        } else if (update.name !== undefined) {
            payload["name"] = requireNonEmpty(update.name, "deleteNamedRange.name");
        }
        applyTabsCriteria(payload, update.tabIds, defaultTabId);
        return { deleteNamedRange: payload };
    }
    if (update.kind === "replaceNamedRangeContent") {
        const hasId = update.namedRangeId !== undefined;
        const hasName = update.namedRangeName !== undefined;
        if (hasId === hasName) {
            throw validationError("invalid_input", "replaceNamedRangeContent requires exactly one of namedRangeId or namedRangeName");
        }
        const payload: Record<string, unknown> = { text: update.text };
        if (update.namedRangeId !== undefined) {
            payload["namedRangeId"] = requireNonEmpty(update.namedRangeId, "replaceNamedRangeContent.namedRangeId");
        } else if (update.namedRangeName !== undefined) {
            payload["namedRangeName"] = requireNonEmpty(update.namedRangeName, "replaceNamedRangeContent.namedRangeName");
        }
        applyTabsCriteria(payload, update.tabIds, defaultTabId);
        return { replaceNamedRangeContent: payload };
    }
    return null;
}

function encodeChipAndTabUpdate(update: Readonly<DocUpdate>, defaultTabId: string | undefined): Record<string, unknown> | null {
    if (update.kind === "insertDate") {
        const props: Record<string, unknown> = {
            timestamp: requireNonEmpty(update.timestamp, "insertDate.timestamp"),
            dateFormat: update.dateFormat,
        };
        if (update.timeFormat !== undefined) props["timeFormat"] = update.timeFormat;
        if (update.timeZoneId !== undefined) props["timeZoneId"] = update.timeZoneId;
        if (update.locale !== undefined) props["locale"] = update.locale;
        const payload: Record<string, unknown> = { dateElementProperties: props };
        applyLocationTarget(payload, update.location, defaultTabId);
        return { insertDate: payload };
    }
    if (update.kind === "insertPerson") {
        const props: Record<string, unknown> = { email: requireNonEmpty(update.email, "insertPerson.email") };
        const payload: Record<string, unknown> = { personProperties: props };
        applyLocationTarget(payload, update.location, defaultTabId);
        return { insertPerson: payload };
    }
    if (update.kind === "addDocumentTab") {
        const props: Record<string, unknown> = { title: update.title };
        if (update.index !== undefined) props["index"] = requireNonNegInt(update.index, "addDocumentTab.index");
        if (update.parentTabId !== undefined) props["parentTabId"] = requireNonEmpty(update.parentTabId, "addDocumentTab.parentTabId");
        if (update.iconEmoji !== undefined && update.iconEmoji.length > 0) props["iconEmoji"] = update.iconEmoji;
        return { addDocumentTab: { tabProperties: props } };
    }
    if (update.kind === "deleteTab") {
        return { deleteTab: { tabId: requireNonEmpty(update.tabId, "deleteTab.tabId") } };
    }
    if (update.kind === "updateDocumentTabProperties") {
        const tabId = requireNonEmpty(update.tabId, "updateDocumentTabProperties.tabId");
        const encoded = encodeTabPropertiesPatch(tabId, update.properties);
        return {
            updateDocumentTabProperties: {
                tabProperties: encoded.body,
                fields: requireNonEmptyMask(encoded.fields, "updateDocumentTabProperties.properties"),
            },
        };
    }
    return null;
}

function encodeCommentAndSuggestionUpdate(update: Readonly<DocUpdate>, defaultTabId: string | undefined): Record<string, unknown> | null {
    if (update.kind === "insertComment") {
        return encodeInsertComment(update, defaultTabId);
    }
    if (update.kind === "addCommentReply") {
        return encodeAddCommentReply(update);
    }
    if (update.kind === "updateCommentPost") {
        return encodeUpdateCommentPost(update);
    }
    if (update.kind === "deleteComment") {
        return encodeDeleteComment(update);
    }
    if (update.kind === "deleteCommentReply") {
        return encodeDeleteCommentReply(update);
    }
    if (update.kind === "acceptSuggestion") {
        return { acceptSuggestion: { suggestionId: requireNonEmpty(update.suggestionId, "acceptSuggestion.suggestionId") } };
    }
    if (update.kind === "rejectSuggestion") {
        return { rejectSuggestion: { suggestionId: requireNonEmpty(update.suggestionId, "rejectSuggestion.suggestionId") } };
    }
    if (update.kind === "deleteSuggestion") {
        return { deleteSuggestion: { suggestionId: requireNonEmpty(update.suggestionId, "deleteSuggestion.suggestionId") } };
    }
    return null;
}

// Individual comment encoders are exported for top-level comment helpers in `lib.ts` so they
// bypass the full `encodeUpdate` dispatcher and stay within the compiler's authority-analysis limit.
export function encodeInsertComment(
    update: { readonly range: Readonly<DocRange>; readonly content: string; readonly assigneeEmailAddress?: string },
    defaultTabId: string | undefined,
): Record<string, unknown> {
    const payload: Record<string, unknown> = {
        range: rangeApi(update.range, defaultTabId, false),
        content: requireBoundedText(update.content, "insertComment.content"),
    };
    if (update.assigneeEmailAddress !== undefined) {
        payload["assigneeEmailAddress"] = requireBoundedText(
            update.assigneeEmailAddress,
            "insertComment.assigneeEmailAddress",
        );
    }
    return { insertComment: payload };
}

export function encodeUpdateCommentPost(update: Readonly<UpdateCommentPostUpdate>): Record<string, unknown> {
    const payload: Record<string, unknown> = {
        postId: requireNonEmpty(update.postId, "updateCommentPost.postId"),
        content: requireBoundedText(update.content, "updateCommentPost.content"),
    };
    applyThreadTarget(payload, update.commentId, update.suggestionId, "updateCommentPost");
    return { updateCommentPost: payload };
}

export function encodeDeleteComment(update: Readonly<DeleteCommentUpdate>): Record<string, unknown> {
    return { deleteComment: { commentId: requireNonEmpty(update.commentId, "deleteComment.commentId") } };
}

export function encodeDeleteCommentReply(update: Readonly<DeleteCommentReplyUpdate>): Record<string, unknown> {
    const payload: Record<string, unknown> = {
        postId: requireNonEmpty(update.postId, "deleteCommentReply.postId"),
    };
    applyThreadTarget(payload, update.commentId, update.suggestionId, "deleteCommentReply");
    return { deleteCommentReply: payload };
}

export function encodeAddCommentReply(update: Readonly<AddCommentReplyUpdate>): Record<string, unknown> {
    const payload: Record<string, unknown> = {};
    const target = applyThreadTarget(payload, update.commentId, update.suggestionId, "addCommentReply");
    const post: Record<string, unknown> = {};
    let action: CommentAction | undefined;
    if (update.commentAction !== undefined) {
        if (target === "suggestion") {
            throw validationError("invalid_input", "addCommentReply.commentAction cannot be set on a suggestion thread");
        }
        action = validateCommentAction(update.commentAction);
        post["commentAction"] = action;
    }
    if (update.content !== undefined && update.content.trim().length > 0) {
        post["content"] = requireBoundedUtf8(update.content, MAX_COMMENT_UTF8_BYTES, "addCommentReply.content");
    } else if (action === undefined) {
        throw validationError(
            "invalid_input",
            "addCommentReply requires non-empty content or commentAction (RESOLVE or REOPEN)",
        );
    }
    if (update.assigneeEmail !== undefined) {
        if (target === "suggestion") {
            throw validationError("invalid_input", "addCommentReply.assigneeEmail cannot be set on a suggestion thread");
        }
        if (action !== undefined) {
            throw validationError("invalid_input", "addCommentReply.assigneeEmail cannot be combined with commentAction");
        }
        post["assigneeEmail"] = requireBoundedText(update.assigneeEmail, "addCommentReply.assigneeEmail");
    }
    payload["post"] = post;
    return { addCommentReply: payload };
}

function applyThreadTarget(
    payload: Record<string, unknown>,
    commentId: string | undefined,
    suggestionId: string | undefined,
    label: string,
): "comment" | "suggestion" {
    if (commentId !== undefined && suggestionId === undefined) {
        payload["commentId"] = requireNonEmpty(commentId, label + ".commentId");
        return "comment";
    }
    if (suggestionId !== undefined && commentId === undefined) {
        payload["suggestionId"] = requireNonEmpty(suggestionId, label + ".suggestionId");
        return "suggestion";
    }
    throw validationError("invalid_input", label + " requires exactly one of commentId or suggestionId");
}

function validateSuggestionsViewMode(mode: SuggestionsViewMode): SuggestionsViewMode {
    if (!VALID_SUGGESTIONS_MODES.includes(mode)) {
        throw validationError("invalid_input", "Unsupported suggestionsViewMode: " + JSON.stringify(mode));
    }
    return mode;
}

function validateCommentsViewMode(mode: CommentsViewMode): CommentsViewMode {
    if (!VALID_COMMENTS_MODES.includes(mode)) {
        throw validationError("invalid_input", "Unsupported commentsViewMode: " + JSON.stringify(mode));
    }
    return mode;
}

function validateCommentAction(action: CommentAction): CommentAction {
    if (!VALID_COMMENT_ACTIONS.includes(action)) {
        throw validationError("invalid_input", "Unsupported commentAction: " + JSON.stringify(action));
    }
    return action;
}

function requireBoundedText(value: string, label: string): string {
    return requireBoundedUtf8(requireNonEmpty(value, label), MAX_COMMENT_UTF8_BYTES, label);
}

function requireBoundedUtf8(value: string, maxBytes: number, label: string): string {
    const bytes = utf8ByteLength(value);
    if (bytes > maxBytes) {
        throw validationError(
            "invalid_input",
            label + " must not exceed " + maxBytes.toString() + " UTF-8 bytes (got " + bytes.toString() + ")",
        );
    }
    return value;
}

function utf8ByteLength(value: string): number {
    let bytes = 0;
    for (let i = 0; i < value.length; i++) {
        const code = value.charCodeAt(i);
        if (code <= 0x7f) {
            bytes += 1;
        } else if (code <= 0x7ff) {
            bytes += 2;
        } else if (code >= 0xd800 && code <= 0xdbff && i + 1 < value.length) {
            const next = value.charCodeAt(i + 1);
            if (next >= 0xdc00 && next <= 0xdfff) {
                bytes += 4;
                i++;
            } else {
                bytes += 3;
            }
        } else {
            bytes += 3;
        }
    }
    return bytes;
}

// ---------------------------------------------------------------------------
// Style patch encoders (auto-deriving Google Docs `fields` masks)
// ---------------------------------------------------------------------------

interface EncodedPatch {
    body: Record<string, unknown>;
    fields: string[];
}

function requireNonEmptyMask(fields: string[], label: string): string {
    if (fields.length === 0) {
        throw validationError("empty_style_patch", label + " requires at least one field to update");
    }
    return fields.join(",");
}

function encodeTextStylePatch(style: TextStylePatch): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    if (style.bold !== undefined) { body["bold"] = style.bold; fields.push("bold"); }
    if (style.italic !== undefined) { body["italic"] = style.italic; fields.push("italic"); }
    if (style.underline !== undefined) { body["underline"] = style.underline; fields.push("underline"); }
    if (style.strikethrough !== undefined) { body["strikethrough"] = style.strikethrough; fields.push("strikethrough"); }
    if (style.smallCaps !== undefined) { body["smallCaps"] = style.smallCaps; fields.push("smallCaps"); }
    if (style.backgroundColor !== undefined) {
        fields.push("backgroundColor");
        if (style.backgroundColor !== null) body["backgroundColor"] = optionalColorApi(style.backgroundColor, "style.backgroundColor");
    }
    if (style.foregroundColor !== undefined) {
        fields.push("foregroundColor");
        if (style.foregroundColor !== null) body["foregroundColor"] = optionalColorApi(style.foregroundColor, "style.foregroundColor");
    }
    if (style.fontSizePt !== undefined) {
        fields.push("fontSize");
        if (style.fontSizePt !== null) body["fontSize"] = ptApi(style.fontSizePt, "style.fontSizePt");
    }
    if (style.fontFamily !== undefined || style.fontWeight !== undefined) {
        fields.push("weightedFontFamily");
        if (style.fontFamily === null) {
            if (style.fontWeight !== undefined) {
                throw validationError("invalid_input", "style.fontWeight cannot be set when style.fontFamily is null");
            }
        } else {
            if (style.fontFamily === undefined) {
                throw validationError("invalid_input", "style.fontFamily is required when style.fontWeight is set");
            }
            const wff: Record<string, unknown> = { fontFamily: requireNonEmpty(style.fontFamily, "style.fontFamily") };
            if (style.fontWeight !== undefined) wff["weight"] = requirePosInt(style.fontWeight, "style.fontWeight");
            body["weightedFontFamily"] = wff;
        }
    }
    if (style.baselineOffset !== undefined) { body["baselineOffset"] = style.baselineOffset; fields.push("baselineOffset"); }
    if (style.link !== undefined) {
        fields.push("link");
        if (style.link !== null) body["link"] = linkApi(style.link);
    }
    return { body: body, fields: fields };
}

function encodeParagraphStylePatch(style: ParagraphStylePatch): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    if (style.namedStyleType !== undefined) { body["namedStyleType"] = style.namedStyleType; fields.push("namedStyleType"); }
    if (style.alignment !== undefined) { body["alignment"] = style.alignment; fields.push("alignment"); }
    if (style.lineSpacing !== undefined) { body["lineSpacing"] = requireFinite(style.lineSpacing, "style.lineSpacing"); fields.push("lineSpacing"); }
    if (style.direction !== undefined) { body["direction"] = style.direction; fields.push("direction"); }
    if (style.spacingMode !== undefined) { body["spacingMode"] = style.spacingMode; fields.push("spacingMode"); }
    if (style.spaceAbovePt !== undefined) { body["spaceAbove"] = ptApi(style.spaceAbovePt, "style.spaceAbovePt"); fields.push("spaceAbove"); }
    if (style.spaceBelowPt !== undefined) { body["spaceBelow"] = ptApi(style.spaceBelowPt, "style.spaceBelowPt"); fields.push("spaceBelow"); }
    if (style.borderBetween !== undefined) {
        fields.push("borderBetween");
        if (style.borderBetween !== null) body["borderBetween"] = paragraphBorderApi(style.borderBetween, "style.borderBetween");
    }
    if (style.borderTop !== undefined) {
        fields.push("borderTop");
        if (style.borderTop !== null) body["borderTop"] = paragraphBorderApi(style.borderTop, "style.borderTop");
    }
    if (style.borderBottom !== undefined) {
        fields.push("borderBottom");
        if (style.borderBottom !== null) body["borderBottom"] = paragraphBorderApi(style.borderBottom, "style.borderBottom");
    }
    if (style.borderLeft !== undefined) {
        fields.push("borderLeft");
        if (style.borderLeft !== null) body["borderLeft"] = paragraphBorderApi(style.borderLeft, "style.borderLeft");
    }
    if (style.borderRight !== undefined) {
        fields.push("borderRight");
        if (style.borderRight !== null) body["borderRight"] = paragraphBorderApi(style.borderRight, "style.borderRight");
    }
    if (style.indentFirstLinePt !== undefined) { body["indentFirstLine"] = ptApi(style.indentFirstLinePt, "style.indentFirstLinePt"); fields.push("indentFirstLine"); }
    if (style.indentStartPt !== undefined) { body["indentStart"] = ptApi(style.indentStartPt, "style.indentStartPt"); fields.push("indentStart"); }
    if (style.indentEndPt !== undefined) { body["indentEnd"] = ptApi(style.indentEndPt, "style.indentEndPt"); fields.push("indentEnd"); }
    if (style.keepLinesTogether !== undefined) { body["keepLinesTogether"] = style.keepLinesTogether; fields.push("keepLinesTogether"); }
    if (style.keepWithNext !== undefined) { body["keepWithNext"] = style.keepWithNext; fields.push("keepWithNext"); }
    if (style.avoidWidowAndOrphan !== undefined) { body["avoidWidowAndOrphan"] = style.avoidWidowAndOrphan; fields.push("avoidWidowAndOrphan"); }
    if (style.shadingColor !== undefined) {
        fields.push("shading.backgroundColor");
        if (style.shadingColor !== null) {
            body["shading"] = { backgroundColor: optionalColorApi(style.shadingColor, "style.shadingColor") };
        } else {
            body["shading"] = {};
        }
    }
    if (style.pageBreakBefore !== undefined) { body["pageBreakBefore"] = style.pageBreakBefore; fields.push("pageBreakBefore"); }
    return { body: body, fields: fields };
}

function encodeSectionStylePatch(style: SectionStylePatch): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    if (style.columnProperties !== undefined) {
        const cols: Record<string, unknown>[] = [];
        for (const col of style.columnProperties) {
            const c: Record<string, unknown> = {};
            if (col.widthPt !== undefined) c["width"] = ptApi(col.widthPt, "column.widthPt");
            if (col.paddingEndPt !== undefined) c["paddingEnd"] = ptApi(col.paddingEndPt, "column.paddingEndPt");
            cols.push(c);
        }
        body["columnProperties"] = cols;
        fields.push("columnProperties");
    }
    if (style.columnSeparatorStyle !== undefined) { body["columnSeparatorStyle"] = style.columnSeparatorStyle; fields.push("columnSeparatorStyle"); }
    if (style.contentDirection !== undefined) { body["contentDirection"] = style.contentDirection; fields.push("contentDirection"); }
    if (style.marginTopPt !== undefined) { body["marginTop"] = ptApi(style.marginTopPt, "style.marginTopPt"); fields.push("marginTop"); }
    if (style.marginBottomPt !== undefined) { body["marginBottom"] = ptApi(style.marginBottomPt, "style.marginBottomPt"); fields.push("marginBottom"); }
    if (style.marginRightPt !== undefined) { body["marginRight"] = ptApi(style.marginRightPt, "style.marginRightPt"); fields.push("marginRight"); }
    if (style.marginLeftPt !== undefined) { body["marginLeft"] = ptApi(style.marginLeftPt, "style.marginLeftPt"); fields.push("marginLeft"); }
    if (style.marginHeaderPt !== undefined) { body["marginHeader"] = ptApi(style.marginHeaderPt, "style.marginHeaderPt"); fields.push("marginHeader"); }
    if (style.marginFooterPt !== undefined) { body["marginFooter"] = ptApi(style.marginFooterPt, "style.marginFooterPt"); fields.push("marginFooter"); }
    if (style.useFirstPageHeaderFooter !== undefined) { body["useFirstPageHeaderFooter"] = style.useFirstPageHeaderFooter; fields.push("useFirstPageHeaderFooter"); }
    if (style.pageNumberStart !== undefined) {
        fields.push("pageNumberStart");
        if (style.pageNumberStart !== null) body["pageNumberStart"] = requireNonNegInt(style.pageNumberStart, "style.pageNumberStart");
    }
    if (style.flipPageOrientation !== undefined) { body["flipPageOrientation"] = style.flipPageOrientation; fields.push("flipPageOrientation"); }
    return { body: body, fields: fields };
}

function encodeDocumentStylePatch(style: DocumentStylePatch): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    if (style.backgroundColor !== undefined) {
        fields.push("background.color");
        if (style.backgroundColor !== null) {
            body["background"] = { color: optionalColorApi(style.backgroundColor, "style.backgroundColor") };
        } else {
            body["background"] = {};
        }
    }
    if (style.useFirstPageHeaderFooter !== undefined) { body["useFirstPageHeaderFooter"] = style.useFirstPageHeaderFooter; fields.push("useFirstPageHeaderFooter"); }
    if (style.useEvenPageHeaderFooter !== undefined) { body["useEvenPageHeaderFooter"] = style.useEvenPageHeaderFooter; fields.push("useEvenPageHeaderFooter"); }
    if (style.pageNumberStart !== undefined) {
        fields.push("pageNumberStart");
        if (style.pageNumberStart !== null) body["pageNumberStart"] = requireNonNegInt(style.pageNumberStart, "style.pageNumberStart");
    }
    if (style.marginTopPt !== undefined) { body["marginTop"] = ptApi(style.marginTopPt, "style.marginTopPt"); fields.push("marginTop"); }
    if (style.marginBottomPt !== undefined) { body["marginBottom"] = ptApi(style.marginBottomPt, "style.marginBottomPt"); fields.push("marginBottom"); }
    if (style.marginRightPt !== undefined) { body["marginRight"] = ptApi(style.marginRightPt, "style.marginRightPt"); fields.push("marginRight"); }
    if (style.marginLeftPt !== undefined) { body["marginLeft"] = ptApi(style.marginLeftPt, "style.marginLeftPt"); fields.push("marginLeft"); }
    if (style.pageSize !== undefined) { body["pageSize"] = sizePtApi(style.pageSize); fields.push("pageSize"); }
    if (style.marginHeaderPt !== undefined) { body["marginHeader"] = ptApi(style.marginHeaderPt, "style.marginHeaderPt"); fields.push("marginHeader"); }
    if (style.marginFooterPt !== undefined) { body["marginFooter"] = ptApi(style.marginFooterPt, "style.marginFooterPt"); fields.push("marginFooter"); }
    if (style.useCustomHeaderFooterMargins !== undefined) { body["useCustomHeaderFooterMargins"] = style.useCustomHeaderFooterMargins; fields.push("useCustomHeaderFooterMargins"); }
    if (style.flipPageOrientation !== undefined) { body["flipPageOrientation"] = style.flipPageOrientation; fields.push("flipPageOrientation"); }
    return { body: body, fields: fields };
}

function encodeTableCellStylePatch(style: TableCellStylePatch): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    if (style.backgroundColor !== undefined) {
        fields.push("backgroundColor");
        if (style.backgroundColor !== null) body["backgroundColor"] = optionalColorApi(style.backgroundColor, "style.backgroundColor");
    }
    if (style.borderLeft !== undefined) {
        fields.push("borderLeft");
        if (style.borderLeft !== null) body["borderLeft"] = tableCellBorderApi(style.borderLeft, "style.borderLeft");
    }
    if (style.borderRight !== undefined) {
        fields.push("borderRight");
        if (style.borderRight !== null) body["borderRight"] = tableCellBorderApi(style.borderRight, "style.borderRight");
    }
    if (style.borderTop !== undefined) {
        fields.push("borderTop");
        if (style.borderTop !== null) body["borderTop"] = tableCellBorderApi(style.borderTop, "style.borderTop");
    }
    if (style.borderBottom !== undefined) {
        fields.push("borderBottom");
        if (style.borderBottom !== null) body["borderBottom"] = tableCellBorderApi(style.borderBottom, "style.borderBottom");
    }
    if (style.paddingLeftPt !== undefined) { body["paddingLeft"] = ptApi(style.paddingLeftPt, "style.paddingLeftPt"); fields.push("paddingLeft"); }
    if (style.paddingRightPt !== undefined) { body["paddingRight"] = ptApi(style.paddingRightPt, "style.paddingRightPt"); fields.push("paddingRight"); }
    if (style.paddingTopPt !== undefined) { body["paddingTop"] = ptApi(style.paddingTopPt, "style.paddingTopPt"); fields.push("paddingTop"); }
    if (style.paddingBottomPt !== undefined) { body["paddingBottom"] = ptApi(style.paddingBottomPt, "style.paddingBottomPt"); fields.push("paddingBottom"); }
    if (style.contentAlignment !== undefined) { body["contentAlignment"] = style.contentAlignment; fields.push("contentAlignment"); }
    return { body: body, fields: fields };
}

function encodeTableRowStylePatch(style: TableRowStylePatch): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    if (style.minRowHeightPt !== undefined) { body["minRowHeight"] = ptApi(style.minRowHeightPt, "style.minRowHeightPt"); fields.push("minRowHeight"); }
    if (style.tableHeader !== undefined) { body["tableHeader"] = style.tableHeader; fields.push("tableHeader"); }
    if (style.preventOverflow !== undefined) { body["preventOverflow"] = style.preventOverflow; fields.push("preventOverflow"); }
    return { body: body, fields: fields };
}

function encodeTableColumnPropertiesPatch(props: TableColumnPropertiesPatch): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    if (props.widthType !== undefined) { body["widthType"] = props.widthType; fields.push("widthType"); }
    if (props.widthPt !== undefined) { body["width"] = ptApi(props.widthPt, "properties.widthPt"); fields.push("width"); }
    return { body: body, fields: fields };
}

function encodeTabPropertiesPatch(tabId: string, props: TabPropertiesPatch): EncodedPatch {
    const body: Record<string, unknown> = { tabId: tabId };
    const fields: string[] = [];
    if (props.title !== undefined) { body["title"] = props.title; fields.push("title"); }
    if (props.index !== undefined) { body["index"] = requireNonNegInt(props.index, "properties.index"); fields.push("index"); }
    if (props.parentTabId !== undefined) {
        fields.push("parentTabId");
        if (props.parentTabId !== null) body["parentTabId"] = requireNonEmpty(props.parentTabId, "properties.parentTabId");
    }
    if (props.iconEmoji !== undefined) {
        fields.push("iconEmoji");
        if (props.iconEmoji !== null) body["iconEmoji"] = props.iconEmoji;
    }
    return { body: body, fields: fields };
}

// ---------------------------------------------------------------------------
// Primitive encoders & validation helpers
// ---------------------------------------------------------------------------

// Accept strictly `/document/d/<id>(/...)` (rejecting `/document/d/e/...` published URLs)
// or `/document/u/<digits>/d/<id>(/...)`.
function extractDocsPathId(path: string): string | null {
    const parts = path.split("/");
    let idIndex = -1;
    if (parts.length >= 4 && parts[1] === "document" && parts[2] === "d") {
        idIndex = 3;
    } else if (parts.length >= 6 && parts[1] === "document" && parts[2] === "u" && DIGITS_PATTERN.test(parts[3]) && parts[4] === "d") {
        idIndex = 5;
    }
    if (idIndex < 0) return null;
    const candidate = parts[idIndex];
    // `/document/d/e/<published-id>/pub` (and `/document/d/e/...`) is a published web view,
    // not an editable document ID.
    if (candidate === "e" && parts.length > idIndex + 1) {
        return null;
    }
    return DOC_ID_PATTERN.test(candidate) ? candidate : null;
}

function requireNonEmpty(value: string, label: string): string {
    if (value.trim().length === 0) {
        throw validationError("invalid_input", label + " cannot be empty");
    }
    return value;
}

function requireNonNegInt(value: number, label: string): number {
    if (!Number.isSafeInteger(value) || value < 0) {
        throw validationError("invalid_input", label + " must be a non-negative integer, got " + value.toString());
    }
    return value;
}

function requirePosInt(value: number, label: string): number {
    if (!Number.isSafeInteger(value) || value < 1) {
        throw validationError("invalid_input", label + " must be a positive integer, got " + value.toString());
    }
    return value;
}

function requireFinite(value: number, label: string): number {
    if (!Number.isFinite(value)) {
        throw validationError("invalid_input", label + " must be a finite number");
    }
    return value;
}

function ptApi(value: number, label: string): Record<string, unknown> {
    return { magnitude: requireFinite(value, label), unit: "PT" };
}

function sizePtApi(size: SizePt): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    if (size.widthPt !== undefined) out["width"] = ptApi(size.widthPt, "widthPt");
    if (size.heightPt !== undefined) out["height"] = ptApi(size.heightPt, "heightPt");
    return out;
}

function optionalColorApi(input: ColorHex, label: string): Record<string, unknown> {
    const s = input.trim();
    let red = 0;
    let green = 0;
    let blue = 0;
    if (HEX_LONG.test(s)) {
        red = parseInt(s.slice(1, 3), 16) / 255;
        green = parseInt(s.slice(3, 5), 16) / 255;
        blue = parseInt(s.slice(5, 7), 16) / 255;
    } else if (HEX_SHORT.test(s)) {
        const r = s.slice(1, 2);
        const g = s.slice(2, 3);
        const b = s.slice(3, 4);
        red = parseInt(r + r, 16) / 255;
        green = parseInt(g + g, 16) / 255;
        blue = parseInt(b + b, 16) / 255;
    } else {
        throw validationError("invalid_color", label + " must be a CSS hex color (#RGB or #RRGGBB), got " + JSON.stringify(input));
    }
    return { color: { rgbColor: { red: red, green: green, blue: blue } } };
}

function linkApi(input: LinkInput): Record<string, unknown> {
    if (typeof input === "string") {
        return { url: requireNonEmpty(input, "link URL") };
    }
    if (input.kind === "url") {
        return { url: requireNonEmpty(input.url, "link.url") };
    }
    if (input.kind === "bookmark") {
        const id = requireNonEmpty(input.bookmarkId, "link.bookmarkId");
        if (input.tabId !== undefined) {
            return { bookmark: { id: id, tabId: requireNonEmpty(input.tabId, "link.tabId") } };
        }
        return { bookmarkId: id };
    }
    if (input.kind === "heading") {
        const id = requireNonEmpty(input.headingId, "link.headingId");
        if (input.tabId !== undefined) {
            return { heading: { id: id, tabId: requireNonEmpty(input.tabId, "link.tabId") } };
        }
        return { headingId: id };
    }
    return { tabId: requireNonEmpty(input.tabId, "link.tabId") };
}

function applyTabId(target: Record<string, unknown>, ownTabId: string | undefined, defaultTabId: string | undefined): void {
    const tabId = ownTabId !== undefined ? ownTabId : defaultTabId;
    if (tabId !== undefined && tabId.length > 0) {
        target["tabId"] = requireNonEmpty(tabId, "tabId");
    }
}

function applyTabsCriteria(target: Record<string, unknown>, ownTabIds: readonly string[] | undefined, defaultTabId: string | undefined): void {
    if (ownTabIds !== undefined) {
        if (ownTabIds.length === 0) {
            throw validationError("invalid_input", "tabIds cannot be empty");
        }
        const validated: string[] = [];
        for (const id of ownTabIds) {
            validated.push(requireNonEmpty(id, "tabIds"));
        }
        target["tabsCriteria"] = { tabIds: validated };
        return;
    }
    if (defaultTabId !== undefined && defaultTabId.length > 0) {
        target["tabsCriteria"] = { tabIds: [requireNonEmpty(defaultTabId, "tabId")] };
    }
}

function indexLocationApi(loc: IndexLocation, defaultTabId: string | undefined): Record<string, unknown> {
    const out: Record<string, unknown> = { index: requireNonNegInt(loc.index, "location.index") };
    if (loc.segmentId !== undefined && loc.segmentId.length > 0) out["segmentId"] = loc.segmentId;
    applyTabId(out, loc.tabId, defaultTabId);
    return out;
}

function applyLocationTarget(target: Record<string, unknown>, loc: DocLocation, defaultTabId: string | undefined): void {
    if ("endOfSegment" in loc && loc.endOfSegment === true) {
        const eos: Record<string, unknown> = {};
        if (loc.segmentId !== undefined && loc.segmentId.length > 0) eos["segmentId"] = loc.segmentId;
        applyTabId(eos, loc.tabId, defaultTabId);
        target["endOfSegmentLocation"] = eos;
        return;
    }
    const idx = loc as IndexLocation;
    target["location"] = indexLocationApi(idx, defaultTabId);
}

function rangeApi(range: Readonly<DocRange>, defaultTabId: string | undefined, allowEmpty: boolean): Record<string, unknown> {
    const start = requireNonNegInt(range.startIndex, "range.startIndex");
    const end = requireNonNegInt(range.endIndex, "range.endIndex");
    if (allowEmpty ? end < start : end <= start) {
        throw validationError(
            "invalid_range",
            "range.endIndex (" + end.toString() + ") must be " + (allowEmpty ? ">=" : ">") + " range.startIndex (" + start.toString() + ")",
        );
    }
    const out: Record<string, unknown> = { startIndex: start, endIndex: end };
    if (range.segmentId !== undefined && range.segmentId.length > 0) out["segmentId"] = range.segmentId;
    applyTabId(out, range.tabId, defaultTabId);
    return out;
}

function tableCellLocationApi(cell: TableCellLocation, defaultTabId: string | undefined): Record<string, unknown> {
    return {
        tableStartLocation: indexLocationApi(cell.tableStartLocation, defaultTabId),
        rowIndex: requireNonNegInt(cell.rowIndex, "tableCellLocation.rowIndex"),
        columnIndex: requireNonNegInt(cell.columnIndex, "tableCellLocation.columnIndex"),
    };
}

function tableRangeApi(tr: TableRange, defaultTabId: string | undefined): Record<string, unknown> {
    return {
        tableCellLocation: tableCellLocationApi(tr.tableCellLocation, defaultTabId),
        rowSpan: requirePosInt(tr.rowSpan, "tableRange.rowSpan"),
        columnSpan: requirePosInt(tr.columnSpan, "tableRange.columnSpan"),
    };
}

function paragraphBorderApi(border: ParagraphBorderInput, label: string): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    if (border.color !== undefined) out["color"] = optionalColorApi(border.color, label + ".color");
    if (border.widthPt !== undefined) out["width"] = ptApi(border.widthPt, label + ".widthPt");
    if (border.paddingPt !== undefined) out["padding"] = ptApi(border.paddingPt, label + ".paddingPt");
    if (border.dashStyle !== undefined) out["dashStyle"] = border.dashStyle;
    return out;
}

function tableCellBorderApi(border: TableCellBorderInput, label: string): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    if (border.color !== undefined) out["color"] = optionalColorApi(border.color, label + ".color");
    if (border.widthPt !== undefined) out["width"] = ptApi(border.widthPt, label + ".widthPt");
    if (border.dashStyle !== undefined) out["dashStyle"] = border.dashStyle;
    return out;
}

function parseUrlOrThrow(
    trimmed: string,
    code: string,
    message: string,
): URL {
    try {
        return parse(trimmed);
    } catch (_err) {
        throw validationError(code, message);
    }
}

function requireImageUri(uri: string): string {
    const trimmed = uri.trim();
    if (trimmed.length === 0) throw validationError("invalid_input", "Image URI cannot be empty");
    const parsed = parseUrlOrThrow(trimmed, "invalid_input", "Malformed image URI: " + JSON.stringify(uri));
    if (parsed.protocol !== "https" && parsed.protocol !== "http") {
        throw validationError("invalid_input", "Image URI must use http or https, got " + JSON.stringify(uri));
    }
    return trimmed;
}
