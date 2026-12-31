import { get, post, put, Response } from "submilli:http";
import * as secrets from "submilli:secrets";
import { check } from "submilli:security";
import { encodeComponent, encodeQuery } from "submilli:url";
import { decodeGoogleError, SheetsError, validationError } from "./errors";
import { formatA1 } from "./helpers";
import {
    parseAppendValuesResult,
    parseBatchClearValuesResult,
    parseBatchGetValues,
    parseBatchUpdateResult,
    parseBatchUpdateValuesResult,
    parseClearValuesResult,
    parseSpreadsheet,
    parseUpdateValuesResult,
    parseValueRange,
} from "./parse";
import {
    encodeAddCommentReply,
    encodeColorStyle,
    encodeDeleteComment,
    encodeDeleteCommentReply,
    encodeInsertComment,
    encodeUpdate,
    encodeUpdateCommentPost,
    encodeValueRangeInput,
    encodeValuesGrid,
    normalizeSpreadsheetId,
    requireRange,
    resolveCommentsViewMode,
    validateCommentsViewMode,
    validateDateTimeRenderOption,
    validateDimension,
    validateInitialSheets,
    validateInsertDataOption,
    validateValueInputOption,
    validateValueRenderOption,
} from "./request";
import {
    AddCommentOptions,
    AppendValuesOptions,
    AppendValuesResult,
    BatchClearValuesResult,
    BatchUpdateOptions,
    BatchUpdateResult,
    BatchUpdateValuesOptions,
    BatchUpdateValuesResult,
    CellValue,
    ClearValuesResult,
    CommentPost,
    CommentThread,
    CreateSpreadsheetOptions,
    DateTimeRenderOption,
    GetSpreadsheetOptions,
    GetValuesOptions,
    GridCoordinate,
    InitialSheetSpec,
    ReplyToCommentInput,
    SheetUpdate,
    Spreadsheet,
    UpdateReply,
    UpdateValuesOptions,
    UpdateValuesResult,
    ValueRange,
    ValueRangeInput,
    ValueRenderOption,
} from "./types";

export { SheetsError } from "./errors";
export {
    columnToLetter,
    findCells,
    formatA1,
    fromRecords,
    getCommentLocation,
    getSheet,
    letterToColumn,
    parseA1,
    toCsv,
    toMarkdown,
    toRecords,
} from "./helpers";
export type {
    AddChartUpdate,
    AddCommentOptions,
    AddCommentReplyUpdate,
    AddConditionalFormatRuleUpdate,
    AddFilterViewUpdate,
    AddNamedRangeUpdate,
    AddProtectedRangeUpdate,
    AddSheetUpdate,
    AppendCellsUpdate,
    AppendDimensionUpdate,
    AppendValuesOptions,
    AppendValuesResult,
    AutoFillUpdate,
    AutoResizeDimensionsUpdate,
    BasicChartSpecInput,
    BasicChartType,
    BasicFilter,
    BatchClearValuesResult,
    BatchUpdateOptions,
    BatchUpdateResult,
    BatchUpdateValuesOptions,
    BatchUpdateValuesResult,
    BooleanCondition,
    Border,
    Borders,
    BorderStyle,
    CellData,
    CellFormat,
    CellFormatPatch,
    CellInput,
    CellMatch,
    CellValue,
    ChartLegendPosition,
    ChartPositionInput,
    ChartStackedType,
    ClearBasicFilterUpdate,
    ClearValuesResult,
    ColorHex,
    CommentAction,
    CommentAnchor,
    CommentLocation,
    CommentPost,
    CommentsViewMode,
    CommentThread,
    CommentThreadStatus,
    CommentUpdateState,
    ConditionalFormatRule,
    ConditionType,
    ConditionValue,
    CopyPasteUpdate,
    CreateSpreadsheetOptions,
    CutPasteUpdate,
    DataValidationRule,
    DateTimeRenderOption,
    DeleteCommentReplyUpdate,
    DeleteCommentUpdate,
    DeleteConditionalFormatRuleUpdate,
    DeleteDimensionUpdate,
    DeleteDuplicatesUpdate,
    DeleteEmbeddedObjectUpdate,
    DeleteFilterViewUpdate,
    DeleteNamedRangeUpdate,
    DeleteProtectedRangeUpdate,
    DeleteRangeUpdate,
    DeleteSheetUpdate,
    DelimiterType,
    Dimension,
    DimensionPropertiesPatch,
    DimensionRange,
    DuplicateSheetUpdate,
    EmbeddedChart,
    ErrorValue,
    ExtendedValue,
    FilterCriteria,
    FilterView,
    FindCellsOptions,
    FindReplaceUpdate,
    GetSpreadsheetOptions,
    GetValuesOptions,
    GridCoordinate,
    GridData,
    GridProperties,
    GridRange,
    HorizontalAlign,
    InitialSheetSpec,
    InsertCommentUpdate,
    InsertDataOption,
    InsertDimensionUpdate,
    InsertRangeUpdate,
    MergeCellsUpdate,
    MergeType,
    MoveDimensionUpdate,
    NamedRange,
    NumberFormat,
    NumberFormatType,
    Padding,
    ParsedA1Range,
    PasteDataUpdate,
    PasteOrientation,
    PasteType,
    PostAuthor,
    ProtectedRange,
    RecalculationInterval,
    RepeatCellUpdate,
    ReplyToCommentInput,
    RowData,
    SetBasicFilterUpdate,
    SetDataValidationUpdate,
    Sheet,
    SheetProperties,
    SheetPropertiesPatch,
    SheetUpdate,
    SortOrder,
    SortRangeUpdate,
    SortSpec,
    Spreadsheet,
    SpreadsheetProperties,
    SpreadsheetPropertiesPatch,
    TextFormat,
    TextFormatPatch,
    TextToColumnsUpdate,
    ToMarkdownOptions,
    ToRecordsOptions,
    TrimWhitespaceUpdate,
    UnmergeCellsUpdate,
    UpdateBordersUpdate,
    UpdateCellsUpdate,
    UpdateChartSpecUpdate,
    UpdateCommentPostUpdate,
    UpdateConditionalFormatRuleUpdate,
    UpdateDimensionPropertiesUpdate,
    UpdateNamedRangeUpdate,
    UpdateProtectedRangeUpdate,
    UpdateReply,
    UpdateSheetPropertiesUpdate,
    UpdateSpreadsheetPropertiesUpdate,
    UpdateValuesOptions,
    UpdateValuesResult,
    ValueInputOption,
    ValueRange,
    ValueRangeInput,
    ValueRenderOption,
    VerticalAlign,
    WrapStrategy,
} from "./types";

const API = "https://sheets.googleapis.com/v4/";
const DEFAULT_HEADER_BG = "#f1f3f4";
const DEFAULT_ROW_COUNT = 1000;
const DEFAULT_COLUMN_COUNT = 26;

interface ResponseRenderOptions {
    includeValuesInResponse?: boolean;
    responseValueRenderOption?: ValueRenderOption;
    responseDateTimeRenderOption?: DateTimeRenderOption;
}

/**
 * Fetch a Google Spreadsheet's metadata (and optionally cell grid data and comments), returning `null` when absent.
 * Accepts either a raw spreadsheet ID (same as Drive `file.id`) or a `docs.google.com/spreadsheets/d/<id>/...` URL.
 * Pass `{ includeComments: true }` to populate `spreadsheet.comments` (with `comment.location` including A1 address pre-resolved for anchored comments) and per-sheet `commentAnchors`.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param options Optional `includeGridData`, A1 `ranges` filter, `commentsViewMode`, or `includeComments`.
 * @returns The parsed `Spreadsheet`, or `null` when the spreadsheet does not exist (HTTP 404).
 * @capability submilli/google-sheets.getSpreadsheet { spreadsheetId: string }
 */
export function getSpreadsheet(spreadsheetRef: string, options: Readonly<GetSpreadsheetOptions> = {}): Spreadsheet | null {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.getSpreadsheet", { spreadsheetId: spreadsheetId });
    return fetchSpreadsheet(spreadsheetId, options);
}

/**
 * Create a new Google Spreadsheet, optionally defining initial tabs with headers, data rows,
 * frozen/styled header rows, and auto-resized columns.
 * @param title Spreadsheet title.
 * @param options Optional `locale`, `timeZone`, and initial `sheets` definitions.
 * @returns The created `Spreadsheet` with its `spreadsheetId`, `spreadsheetUrl`, and `sheets`.
 * @capability submilli/google-sheets.createSpreadsheet {}
 */
export function createSpreadsheet(title: string, options: Readonly<CreateSpreadsheetOptions> = {}): Spreadsheet {
    check("submilli/google-sheets.createSpreadsheet", {});
    const cleanTitle = title.trim();
    if (cleanTitle.length === 0) {
        throw validationError("invalid_input", "title cannot be empty");
    }
    const sheets = options.sheets;
    if (sheets !== undefined && sheets.length > 0) {
        validateInitialSheets(sheets);
    }
    const locale = options.locale !== undefined ? options.locale.trim() : undefined;
    if (locale !== undefined && locale.length === 0) {
        throw validationError("invalid_input", "locale cannot be empty");
    }
    const timeZone = options.timeZone !== undefined ? options.timeZone.trim() : undefined;
    if (timeZone !== undefined && timeZone.length === 0) {
        throw validationError("invalid_input", "timeZone cannot be empty");
    }

    const props: Record<string, unknown> = { title: cleanTitle };
    if (locale !== undefined) props["locale"] = locale;
    if (timeZone !== undefined) props["timeZone"] = timeZone;

    const payload: Record<string, unknown> = { properties: props };
    if (sheets !== undefined && sheets.length > 0) {
        const sheetDefs: Record<string, unknown>[] = [];
        for (let i = 0; i < sheets.length; i += 1) {
            const spec = sheets[i];
            const sp: Record<string, unknown> = { title: spec.title, index: i };
            if (spec.tabColor !== undefined) sp["tabColorStyle"] = encodeColorStyle(spec.tabColor, "sheets[].tabColor");
            const gp: Record<string, unknown> = {};
            const hasHeaders = spec.headers !== undefined && spec.headers.length > 0;
            if (hasHeaders && spec.freezeHeaderRow !== false) {
                gp["frozenRowCount"] = 1;
            }
            const totalRows = (hasHeaders ? 1 : 0) + (spec.rows !== undefined ? spec.rows.length : 0);
            let maxCols = hasHeaders && spec.headers !== undefined ? spec.headers.length : 0;
            if (spec.rows !== undefined) {
                for (const row of spec.rows) {
                    if (row.length > maxCols) maxCols = row.length;
                }
            }
            // Pre-size grids exceeding Google Sheets' default 1000x26 bounds so initial writes never fail mid-creation.
            if (totalRows > DEFAULT_ROW_COUNT) gp["rowCount"] = totalRows;
            if (maxCols > DEFAULT_COLUMN_COUNT) gp["columnCount"] = maxCols;
            if (Object.keys(gp).length > 0) sp["gridProperties"] = gp;
            sheetDefs.push({ properties: sp });
        }
        payload["sheets"] = sheetDefs;
    }

    const created = parseSpreadsheet(parseJson(sheetsPost("spreadsheets", payload)));
    if (sheets === undefined || sheets.length === 0) {
        return created;
    }

    populateInitialSheets(created, sheets);
    return created;
}

/**
 * Read cell values from a single A1 range (e.g. `"Sheet1!A1:D20"` or `"Leads"`).
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param range A1 notation range to read.
 * @param options Optional `valueRenderOption`, `dateTimeRenderOption`, and `majorDimension`.
 * @returns The `ValueRange` containing resolved `range`, `majorDimension`, and 2D `values`.
 * @capability submilli/google-sheets.getValues { spreadsheetId: string }
 */
export function getValues(
    spreadsheetRef: string,
    range: string,
    options: Readonly<GetValuesOptions> = {},
): ValueRange {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.getValues", { spreadsheetId: spreadsheetId });
    const cleanRange = requireRange(range);
    const query = buildGetValuesQuery(options);
    const path = "spreadsheets/" + encodeComponent(spreadsheetId) + "/values/" + encodeComponent(cleanRange);
    return parseValueRange(parseJson(requireOk(sheetsRawGet(path, query))));
}

/**
 * Read cell values from multiple A1 ranges in a single HTTP request.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param ranges Non-empty array of A1 notation ranges.
 * @param options Optional `valueRenderOption`, `dateTimeRenderOption`, and `majorDimension`.
 * @returns Array of `ValueRange` objects in request order.
 * @capability submilli/google-sheets.batchGetValues { spreadsheetId: string }
 */
export function batchGetValues(
    spreadsheetRef: string,
    ranges: readonly string[],
    options: Readonly<GetValuesOptions> = {},
): ValueRange[] {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.batchGetValues", { spreadsheetId: spreadsheetId });
    if (ranges.length === 0) {
        throw validationError("invalid_input", "ranges cannot be empty");
    }
    const parts: string[] = [];
    for (const r of ranges) {
        parts.push("ranges=" + encodeComponent(requireRange(r, "ranges[]")));
    }
    const baseQuery = buildGetValuesQuery(options);
    const encodedBase = encodeQuery(baseQuery);
    if (encodedBase.length > 0) parts.push(encodedBase);
    const path = "spreadsheets/" + encodeComponent(spreadsheetId) + "/values:batchGet";
    return parseBatchGetValues(parseJson(requireOk(sheetsRawGetQueryString(path, parts.join("&")))));
}

/**
 * Overwrite cell values in a single A1 range. Defaults to `valueInputOption: "USER_ENTERED"` so
 * numbers, dates, booleans, and `=FORMULAS` work as typed in the Sheets UI.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param range Target A1 range (e.g. `"Sheet1!A1:C3"`).
 * @param values 2D array of `CellValue` items to write.
 * @param options Optional `valueInputOption`, `majorDimension`, and response rendering flags.
 * @returns Summary of the updated range and cell counts.
 * @capability submilli/google-sheets.updateValues { spreadsheetId: string }
 */
export function updateValues(
    spreadsheetRef: string,
    range: string,
    values: readonly (readonly CellValue[])[],
    options: Readonly<UpdateValuesOptions> = {},
): UpdateValuesResult {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.updateValues", { spreadsheetId: spreadsheetId });
    const cleanRange = requireRange(range);
    const inputOpt = options.valueInputOption !== undefined ? validateValueInputOption(options.valueInputOption) : "USER_ENTERED";
    const majorDim = options.majorDimension !== undefined ? validateDimension(options.majorDimension) : "ROWS";
    const query = new Map<string, string>();
    query.set("valueInputOption", inputOpt);
    appendResponseRenderQuery(query, options);
    const body: Record<string, unknown> = {
        range: cleanRange,
        majorDimension: majorDim,
        values: encodeValuesGrid(values, "values"),
    };
    const path = "spreadsheets/" + encodeComponent(spreadsheetId) + "/values/" + encodeComponent(cleanRange);
    return parseUpdateValuesResult(parseJson(sheetsPut(path, query, body)));
}

/**
 * Write cell values to multiple A1 ranges in a single atomic request.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param data Non-empty array of `{ range, values, majorDimension? }` updates.
 * @param options Optional `valueInputOption` (default `"USER_ENTERED"`) and response flags.
 * @returns Aggregated totals and per-range `UpdateValuesResult` entries.
 * @capability submilli/google-sheets.batchUpdateValues { spreadsheetId: string }
 */
export function batchUpdateValues(
    spreadsheetRef: string,
    data: readonly Readonly<ValueRangeInput>[],
    options: Readonly<BatchUpdateValuesOptions> = {},
): BatchUpdateValuesResult {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.batchUpdateValues", { spreadsheetId: spreadsheetId });
    return sendBatchUpdateValues(spreadsheetId, data, options);
}

/**
 * Append rows to the end of a table detected at `range` (e.g. `"Sheet1!A:D"` or `"Sheet1"`).
 * Defaults to `valueInputOption: "USER_ENTERED"` and `insertDataOption: "INSERT_ROWS"`.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param range A1 range identifying the table to append to.
 * @param values Non-empty 2D array of `CellValue` rows to append.
 * @param options Optional `valueInputOption`, `insertDataOption`, `majorDimension`, and response flags.
 * @returns The detected `tableRange` and exact `updates` written.
 * @capability submilli/google-sheets.appendValues { spreadsheetId: string }
 */
export function appendValues(
    spreadsheetRef: string,
    range: string,
    values: readonly (readonly CellValue[])[],
    options: Readonly<AppendValuesOptions> = {},
): AppendValuesResult {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.appendValues", { spreadsheetId: spreadsheetId });
    const cleanRange = requireRange(range);
    if (values.length === 0) {
        throw validationError("invalid_input", "values cannot be empty");
    }
    const inputOpt = options.valueInputOption !== undefined ? validateValueInputOption(options.valueInputOption) : "USER_ENTERED";
    const insertOpt = options.insertDataOption !== undefined ? validateInsertDataOption(options.insertDataOption) : "INSERT_ROWS";
    const majorDim = options.majorDimension !== undefined ? validateDimension(options.majorDimension) : "ROWS";
    const query = new Map<string, string>();
    query.set("valueInputOption", inputOpt);
    query.set("insertDataOption", insertOpt);
    appendResponseRenderQuery(query, options);
    const body: Record<string, unknown> = {
        range: cleanRange,
        majorDimension: majorDim,
        values: encodeValuesGrid(values, "values"),
    };
    const encodedQuery = encodeQuery(query);
    const path = "spreadsheets/" + encodeComponent(spreadsheetId) + "/values/" + encodeComponent(cleanRange) + ":append?" + encodedQuery;
    return parseAppendValuesResult(parseJson(sheetsPost(path, body)));
}

/**
 * Clear cell values from a single A1 range while preserving formatting, notes, and data validation.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param range A1 range to clear.
 * @returns The `spreadsheetId` and resolved `clearedRange`.
 * @capability submilli/google-sheets.clearValues { spreadsheetId: string }
 */
export function clearValues(spreadsheetRef: string, range: string): ClearValuesResult {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.clearValues", { spreadsheetId: spreadsheetId });
    const cleanRange = requireRange(range);
    const path = "spreadsheets/" + encodeComponent(spreadsheetId) + "/values/" + encodeComponent(cleanRange) + ":clear";
    return parseClearValuesResult(parseJson(sheetsPost(path, {})));
}

/**
 * Clear cell values from multiple A1 ranges in one request while preserving formatting.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param ranges Non-empty array of A1 ranges to clear.
 * @returns The `spreadsheetId` and resolved `clearedRanges`.
 * @capability submilli/google-sheets.batchClearValues { spreadsheetId: string }
 */
export function batchClearValues(spreadsheetRef: string, ranges: readonly string[]): BatchClearValuesResult {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.batchClearValues", { spreadsheetId: spreadsheetId });
    if (ranges.length === 0) {
        throw validationError("invalid_input", "ranges cannot be empty");
    }
    const cleanRanges: string[] = [];
    for (const r of ranges) {
        cleanRanges.push(requireRange(r, "ranges[]"));
    }
    const path = "spreadsheets/" + encodeComponent(spreadsheetId) + "/values:batchClear";
    return parseBatchClearValuesResult(parseJson(sheetsPost(path, { ranges: cleanRanges })));
}

/**
 * Apply an atomic batch of strongly-typed `SheetUpdate` mutations (tabs, formatting, borders,
 * merges, dimensions, sorting, filters, validation, named ranges, conditional formatting,
 * protection, charts, and comments). Every style and property patch computes Google's `fields`
 * mask automatically; pass `null` on clearable properties to reset them.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param updates Non-empty array of typed `SheetUpdate` mutations.
 * @param options Optional response snapshot flags (`includeSpreadsheetInResponse`, `responseRanges`, `responseIncludeGridData`, `commentsViewMode`).
 * @returns Typed `UpdateReply[]` in request order, optional `updatedSpreadsheet`, and optional `commentUpdateState`.
 * @capability submilli/google-sheets.batchUpdate { spreadsheetId: string }
 */
export function batchUpdate(
    spreadsheetRef: string,
    updates: readonly Readonly<SheetUpdate>[],
    options: Readonly<BatchUpdateOptions> = {},
): BatchUpdateResult {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.batchUpdate", { spreadsheetId: spreadsheetId });
    return sendBatchUpdate(spreadsheetId, updates, options);
}

/**
 * Attach a native cell-anchored comment directly to a worksheet cell in Google Sheets.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param coordinate Target cell coordinate (`{ sheetId, rowIndex, columnIndex }`).
 * @param content Plain-text comment body (non-empty, at most 2048 UTF-8 bytes).
 * @param options Optional `assigneeEmailAddress`.
 * @returns The newly created `CommentThread` with its `commentId`, `anchorId`, and `plainTextQuote`.
 * @capability submilli/google-sheets.addComment { spreadsheetId: string }
 */
export function addComment(
    spreadsheetRef: string,
    coordinate: Readonly<GridCoordinate>,
    content: string,
    options: Readonly<AddCommentOptions> = {},
): CommentThread {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.addComment", { spreadsheetId: spreadsheetId });
    const first = sendCommentRequest(spreadsheetId, encodeInsertComment({
        coordinate: coordinate,
        content: content,
        assigneeEmailAddress: options.assigneeEmailAddress,
    }));
    if (first === undefined || first.kind !== "insertComment") {
        throw new SheetsError("invalid_response", "Google Sheets did not return the created comment thread", 0);
    }
    return first.commentThread;
}

/**
 * Reply to, resolve, reopen, or reassign a native Google Sheets comment thread.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param commentId Target comment thread ID (`CommentThread.commentId`).
 * @param input Reply `content`, optional `commentAction` (`"RESOLVE"` or `"REOPEN"`), and/or `assigneeEmail`.
 * @returns The newly created reply `CommentPost`.
 * @capability submilli/google-sheets.replyToComment { spreadsheetId: string }
 */
export function replyToComment(
    spreadsheetRef: string,
    commentId: string,
    input: Readonly<ReplyToCommentInput>,
): CommentPost {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.replyToComment", { spreadsheetId: spreadsheetId });
    const first = sendCommentRequest(spreadsheetId, encodeAddCommentReply({
        kind: "addCommentReply",
        commentId: commentId,
        content: input.content,
        commentAction: input.commentAction,
        assigneeEmail: input.assigneeEmail,
    }));
    if (first === undefined || first.kind !== "addCommentReply") {
        throw new SheetsError("invalid_response", "Google Sheets did not return the created comment reply", 0);
    }
    return first.post;
}

/**
 * Edit the plain-text content of an existing comment post (either the first post via `thread.headPost.postId` or a reply via `reply.postId`).
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param commentId Target comment thread ID (`CommentThread.commentId`).
 * @param postId Target post ID (`thread.headPost.postId` for the first post, or `reply.postId` for a reply).
 * @param content Replacement plain-text body (non-empty, at most 2048 UTF-8 bytes).
 * @capability submilli/google-sheets.updateCommentPost { spreadsheetId: string }
 */
export function updateCommentPost(
    spreadsheetRef: string,
    commentId: string,
    postId: string,
    content: string,
): void {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.updateCommentPost", { spreadsheetId: spreadsheetId });
    sendCommentRequest(spreadsheetId, encodeUpdateCommentPost({
        kind: "updateCommentPost",
        commentId: commentId,
        postId: postId,
        content: content,
    }));
}

/**
 * Delete a native Google Sheets comment thread and all of its replies.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param commentId Target comment thread ID (`CommentThread.commentId`).
 * @capability submilli/google-sheets.deleteComment { spreadsheetId: string }
 */
export function deleteComment(spreadsheetRef: string, commentId: string): void {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.deleteComment", { spreadsheetId: spreadsheetId });
    sendCommentRequest(spreadsheetId, encodeDeleteComment({
        kind: "deleteComment",
        commentId: commentId,
    }));
}

/**
 * Delete a single reply post from a native Google Sheets comment thread.
 * @param spreadsheetRef Spreadsheet ID or Google Sheets URL.
 * @param commentId Target comment thread ID (`CommentThread.commentId`).
 * @param postId Target reply post ID (`reply.postId`).
 * @capability submilli/google-sheets.deleteCommentReply { spreadsheetId: string }
 */
export function deleteCommentReply(
    spreadsheetRef: string,
    commentId: string,
    postId: string,
): void {
    const spreadsheetId = normalizeSpreadsheetId(spreadsheetRef);
    check("submilli/google-sheets.deleteCommentReply", { spreadsheetId: spreadsheetId });
    sendCommentRequest(spreadsheetId, encodeDeleteCommentReply({
        kind: "deleteCommentReply",
        commentId: commentId,
        postId: postId,
    }));
}

// ---------------------------------------------------------------------------
// Internal helpers (ordered below their callers)
// ---------------------------------------------------------------------------

function fetchSpreadsheet(
    spreadsheetId: string,
    options: Readonly<GetSpreadsheetOptions>,
): Spreadsheet | null {
    const parts: string[] = [];
    if (options.includeGridData === true) parts.push("includeGridData=true");
    const commentsMode = resolveCommentsViewMode(options);
    if (commentsMode !== undefined) {
        parts.push("commentsViewMode=" + encodeComponent(commentsMode));
    }
    const ranges = options.ranges;
    if (ranges !== undefined && ranges.length > 0) {
        for (const r of ranges) {
            parts.push("ranges=" + encodeComponent(requireRange(r, "ranges[]")));
        }
    }
    const path = "spreadsheets/" + encodeComponent(spreadsheetId);
    const response = sheetsRawGetQueryString(path, parts.join("&"));
    if (response.status === 404) return null;
    return parseSpreadsheet(parseJson(requireOk(response)));
}

function populateInitialSheets(created: Spreadsheet, specs: readonly Readonly<InitialSheetSpec>[]): void {
    const userEnteredRanges: ValueRangeInput[] = [];
    const rawRanges: ValueRangeInput[] = [];
    const styleUpdates: SheetUpdate[] = [];

    for (let i = 0; i < specs.length; i += 1) {
        const spec = specs[i];
        const sheet = i < created.sheets.length ? created.sheets[i] : undefined;
        const sheetTitle = sheet !== undefined && sheet.properties.title.length > 0 ? sheet.properties.title : spec.title;
        const sheetId = sheet !== undefined ? sheet.properties.sheetId : i;

        const hasHeaders = spec.headers !== undefined && spec.headers.length > 0;
        const headerRow: CellValue[] = [];
        let maxCols = 0;
        if (hasHeaders && spec.headers !== undefined) {
            for (const h of spec.headers) headerRow.push(h);
            maxCols = spec.headers.length;
            styleUpdates.push({
                kind: "repeatCell",
                range: {
                    sheetId: sheetId,
                    startRowIndex: 0,
                    endRowIndex: 1,
                    startColumnIndex: 0,
                    endColumnIndex: spec.headers.length,
                },
                cell: {
                    format: {
                        backgroundColor: spec.headerBackground ?? DEFAULT_HEADER_BG,
                        textFormat: { bold: true },
                    },
                },
            });
        }

        const dataRows = spec.rows !== undefined ? spec.rows : [];
        let dataMaxCols = 0;
        for (const row of dataRows) {
            if (row.length > dataMaxCols) dataMaxCols = row.length;
            if (row.length > maxCols) maxCols = row.length;
        }

        if (spec.valueInputOption === "RAW") {
            const combined: (readonly CellValue[])[] = [];
            if (hasHeaders) combined.push(headerRow);
            for (const row of dataRows) combined.push(row);
            if (combined.length > 0 && maxCols > 0) {
                rawRanges.push({
                    range: formatA1({
                        sheetName: sheetTitle,
                        startRowIndex: 0,
                        endRowIndex: combined.length,
                        startColumnIndex: 0,
                        endColumnIndex: maxCols,
                    }),
                    values: combined,
                    majorDimension: "ROWS",
                });
            }
        } else {
            // Write headers literally (RAW) so labels like "001", "1/2", or "=Total" are never coerced.
            if (hasHeaders) {
                rawRanges.push({
                    range: formatA1({
                        sheetName: sheetTitle,
                        startRowIndex: 0,
                        endRowIndex: 1,
                        startColumnIndex: 0,
                        endColumnIndex: headerRow.length,
                    }),
                    values: [headerRow],
                    majorDimension: "ROWS",
                });
            }
            if (dataRows.length > 0 && dataMaxCols > 0) {
                const startRow = hasHeaders ? 1 : 0;
                userEnteredRanges.push({
                    range: formatA1({
                        sheetName: sheetTitle,
                        startRowIndex: startRow,
                        endRowIndex: startRow + dataRows.length,
                        startColumnIndex: 0,
                        endColumnIndex: dataMaxCols,
                    }),
                    values: dataRows,
                    majorDimension: "ROWS",
                });
            }
        }

        if (spec.autoResizeColumns === true && maxCols > 0) {
            styleUpdates.push({
                kind: "autoResizeDimensions",
                dimensions: { sheetId: sheetId, dimension: "COLUMNS", startIndex: 0, endIndex: maxCols },
            });
        }
    }

    if (rawRanges.length > 0) {
        sendBatchUpdateValues(created.spreadsheetId, rawRanges, { valueInputOption: "RAW" });
    }
    if (userEnteredRanges.length > 0) {
        sendBatchUpdateValues(created.spreadsheetId, userEnteredRanges, { valueInputOption: "USER_ENTERED" });
    }
    if (styleUpdates.length > 0) {
        sendBatchUpdate(created.spreadsheetId, styleUpdates, {});
    }
}

function sendBatchUpdateValues(
    spreadsheetId: string,
    data: readonly Readonly<ValueRangeInput>[],
    options: Readonly<BatchUpdateValuesOptions>,
): BatchUpdateValuesResult {
    if (data.length === 0) {
        throw validationError("empty_updates", "data cannot be empty");
    }
    const inputOpt = options.valueInputOption !== undefined ? validateValueInputOption(options.valueInputOption) : "USER_ENTERED";
    const encodedData: Record<string, unknown>[] = [];
    for (const entry of data) {
        encodedData.push(encodeValueRangeInput(entry));
    }
    const payload: Record<string, unknown> = {
        valueInputOption: inputOpt,
        data: encodedData,
    };
    if (options.includeValuesInResponse === true) {
        payload["includeValuesInResponse"] = true;
        if (options.responseValueRenderOption !== undefined) {
            payload["responseValueRenderOption"] = validateValueRenderOption(options.responseValueRenderOption);
        }
        if (options.responseDateTimeRenderOption !== undefined) {
            payload["responseDateTimeRenderOption"] = validateDateTimeRenderOption(options.responseDateTimeRenderOption);
        }
    }
    const path = "spreadsheets/" + encodeComponent(spreadsheetId) + "/values:batchUpdate";
    return parseBatchUpdateValuesResult(parseJson(sheetsPost(path, payload)));
}

// Top-level comment helpers encode directly and call `postBatchUpdate` rather than `sendBatchUpdate`
// so each helper stays out of the full `encodeUpdate` call graph for compiler authority analysis.
function sendCommentRequest(spreadsheetId: string, request: Record<string, unknown>): UpdateReply | undefined {
    const res = postBatchUpdate(spreadsheetId, [request], {});
    if (res.commentUpdateState === "ALL_FAILED_UNKNOWN_REASON") {
        throw new SheetsError("comment_failed", "Google Sheets reported that comment updates failed", 0);
    }
    return res.replies.length > 0 ? res.replies[0] : undefined;
}

function sendBatchUpdate(
    spreadsheetId: string,
    updates: readonly Readonly<SheetUpdate>[],
    options: Readonly<BatchUpdateOptions>,
): BatchUpdateResult {
    if (updates.length === 0) {
        throw validationError("empty_updates", "updates cannot be empty");
    }
    const requests: Record<string, unknown>[] = [];
    for (const update of updates) {
        requests.push(encodeUpdate(update));
    }
    return postBatchUpdate(spreadsheetId, requests, options);
}

function postBatchUpdate(
    spreadsheetId: string,
    requests: Record<string, unknown>[],
    options: Readonly<BatchUpdateOptions>,
): BatchUpdateResult {
    const commentsViewMode = options.commentsViewMode !== undefined
        ? validateCommentsViewMode(options.commentsViewMode)
        : undefined;
    const payload: Record<string, unknown> = { requests: requests };
    if (options.includeSpreadsheetInResponse === true) {
        payload["includeSpreadsheetInResponse"] = true;
        if (options.responseRanges !== undefined && options.responseRanges.length > 0) {
            const cleanRanges: string[] = [];
            for (const r of options.responseRanges) cleanRanges.push(requireRange(r, "responseRanges[]"));
            payload["responseRanges"] = cleanRanges;
        }
        if (options.responseIncludeGridData === true) {
            payload["responseIncludeGridData"] = true;
        }
        if (commentsViewMode !== undefined) {
            payload["commentsViewMode"] = commentsViewMode;
        }
    }
    const path = "spreadsheets/" + encodeComponent(spreadsheetId) + ":batchUpdate";
    return parseBatchUpdateResult(parseJson(sheetsPost(path, payload)));
}

function buildGetValuesQuery(options: Readonly<GetValuesOptions>): Map<string, string> {
    const query = new Map<string, string>();
    if (options.valueRenderOption !== undefined) {
        query.set("valueRenderOption", validateValueRenderOption(options.valueRenderOption));
    }
    if (options.dateTimeRenderOption !== undefined) {
        query.set("dateTimeRenderOption", validateDateTimeRenderOption(options.dateTimeRenderOption));
    }
    if (options.majorDimension !== undefined) {
        query.set("majorDimension", validateDimension(options.majorDimension));
    }
    return query;
}

function appendResponseRenderQuery(query: Map<string, string>, options: Readonly<ResponseRenderOptions>): void {
    if (options.includeValuesInResponse !== true) return;
    query.set("includeValuesInResponse", "true");
    if (options.responseValueRenderOption !== undefined) {
        query.set("responseValueRenderOption", validateValueRenderOption(options.responseValueRenderOption));
    }
    if (options.responseDateTimeRenderOption !== undefined) {
        query.set("responseDateTimeRenderOption", validateDateTimeRenderOption(options.responseDateTimeRenderOption));
    }
}

function sheetsRawGet(path: string, query: Map<string, string>): Response {
    return sheetsRawGetQueryString(path, encodeQuery(query));
}

function sheetsRawGetQueryString(path: string, queryString: string): Response {
    return get(API + path + (queryString.length > 0 ? "?" + queryString : ""), authHeaders());
}

function sheetsPost(path: string, payload: Record<string, unknown>): Response {
    return requireOk(post(API + path, payload, authHeaders()));
}

function sheetsPut(path: string, query: Map<string, string>, payload: Record<string, unknown>): Response {
    const encoded = encodeQuery(query);
    return requireOk(put(API + path + (encoded.length > 0 ? "?" + encoded : ""), payload, authHeaders()));
}

function authHeaders(): Map<string, string> {
    const token = secrets.get("GOOGLE_ACCESS_TOKEN");
    if (token === undefined) {
        throw new SheetsError("missing_token", "GOOGLE_ACCESS_TOKEN is not bound", 0);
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
        throw new SheetsError("invalid_response", "Google Sheets returned non-JSON body", response.status);
    }
}
