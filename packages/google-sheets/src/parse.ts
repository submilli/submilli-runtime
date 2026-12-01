import {
    AppendValuesResult,
    BasicFilter,
    BatchClearValuesResult,
    BatchUpdateResult,
    BatchUpdateValuesResult,
    BooleanCondition,
    Border,
    Borders,
    BorderStyle,
    CellData,
    CellFormat,
    CellValue,
    ClearValuesResult,
    ColorHex,
    CommentAnchor,
    CommentPost,
    CommentsViewMode,
    CommentThread,
    CommentThreadStatus,
    CommentUpdateState,
    ConditionalFormatRule,
    ConditionType,
    ConditionValue,
    DataValidationRule,
    Dimension,
    EmbeddedChart,
    ErrorValue,
    ExtendedValue,
    FilterCriteria,
    FilterView,
    GridData,
    GridProperties,
    GridRange,
    NamedRange,
    NumberFormat,
    Padding,
    PostAuthor,
    ProtectedRange,
    RowData,
    Sheet,
    SheetProperties,
    SortOrder,
    SortSpec,
    Spreadsheet,
    SpreadsheetProperties,
    TextFormat,
    UpdateReply,
    UpdateValuesResult,
    ValueRange,
} from "./types";
import { populateCommentLocations } from "./helpers";

const VALID_BORDER_STYLES: BorderStyle[] = [
    "DOTTED",
    "DASHED",
    "SOLID",
    "SOLID_MEDIUM",
    "SOLID_THICK",
    "NONE",
    "DOUBLE",
];

const VALID_CONDITION_TYPES: ConditionType[] = [
    "NUMBER_GREATER",
    "NUMBER_GREATER_THAN_EQ",
    "NUMBER_LESS",
    "NUMBER_LESS_THAN_EQ",
    "NUMBER_EQ",
    "NUMBER_NOT_EQ",
    "NUMBER_BETWEEN",
    "NUMBER_NOT_BETWEEN",
    "TEXT_CONTAINS",
    "TEXT_NOT_CONTAINS",
    "TEXT_STARTS_WITH",
    "TEXT_ENDS_WITH",
    "TEXT_EQ",
    "TEXT_NOT_EQ",
    "TEXT_IS_EMAIL",
    "TEXT_IS_URL",
    "DATE_EQ",
    "DATE_NOT_EQ",
    "DATE_BEFORE",
    "DATE_AFTER",
    "DATE_ON_OR_BEFORE",
    "DATE_ON_OR_AFTER",
    "DATE_BETWEEN",
    "DATE_NOT_BETWEEN",
    "DATE_IS_VALID",
    "ONE_OF_RANGE",
    "ONE_OF_LIST",
    "BLANK",
    "NOT_BLANK",
    "CUSTOM_FORMULA",
    "BOOLEAN",
    "FILTER_EXPRESSION",
];

// ---------------------------------------------------------------------------
// Top-level response parsers (helpers follow below their callers)
// ---------------------------------------------------------------------------

export function parseSpreadsheet(raw: unknown): Spreadsheet {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const props: Record<string, unknown> = asRecord(rec["properties"]) ?? {};
    const spreadsheetProps: SpreadsheetProperties = {
        title: asString(props["title"]),
        locale: asString(props["locale"]),
        autoRecalc: asString(props["autoRecalc"]),
        timeZone: asString(props["timeZone"]),
    };
    const sheets: Sheet[] = [];
    for (const item of asArray(rec["sheets"])) {
        sheets.push(parseSheet(item));
    }
    const namedRanges: NamedRange[] = [];
    for (const nr of asArray(rec["namedRanges"])) {
        namedRanges.push(parseNamedRange(nr));
    }
    const rawCommentsMode = asString(rec["commentsViewMode"]);
    const commentsViewMode: CommentsViewMode =
        rawCommentsMode === "COMMENTS_VIEW_MODE_INCLUDED"
            || rawCommentsMode === "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS"
            ? rawCommentsMode
            : "COMMENTS_VIEW_MODE_OMITTED";
    const comments: CommentThread[] = [];
    for (const rawComment of asArray(rec["comments"])) {
        const parsed = parseCommentThread(rawComment);
        if (parsed !== null) comments.push(parsed);
    }
    populateCommentLocations(sheets, comments);
    return {
        spreadsheetId: asString(rec["spreadsheetId"]),
        spreadsheetUrl: asString(rec["spreadsheetUrl"]),
        properties: spreadsheetProps,
        sheets: sheets,
        namedRanges: namedRanges,
        commentsViewMode: commentsViewMode,
        comments: comments,
    };
}

export function parseValueRange(raw: unknown): ValueRange {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const majorRaw = asString(rec["majorDimension"]);
    const majorDimension: Dimension = majorRaw === "COLUMNS" ? "COLUMNS" : "ROWS";
    const rows: CellValue[][] = [];
    for (const rawRow of asArray(rec["values"])) {
        const row: CellValue[] = [];
        for (const cell of asArray(rawRow)) {
            row.push(parseCellValue(cell));
        }
        rows.push(row);
    }
    return {
        range: asString(rec["range"]),
        majorDimension: majorDimension,
        values: rows,
    };
}

export function parseBatchGetValues(raw: unknown): ValueRange[] {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: ValueRange[] = [];
    for (const item of asArray(rec["valueRanges"])) {
        out.push(parseValueRange(item));
    }
    return out;
}

export function parseUpdateValuesResult(raw: unknown): UpdateValuesResult {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: UpdateValuesResult = {
        spreadsheetId: asString(rec["spreadsheetId"]),
        updatedRange: asString(rec["updatedRange"]),
        updatedRows: asNum(rec["updatedRows"], 0),
        updatedColumns: asNum(rec["updatedColumns"], 0),
        updatedCells: asNum(rec["updatedCells"], 0),
    };
    if (asRecord(rec["updatedData"]) !== null) {
        out.updatedData = parseValueRange(rec["updatedData"]);
    }
    return out;
}

export function parseBatchUpdateValuesResult(raw: unknown): BatchUpdateValuesResult {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const responses: UpdateValuesResult[] = [];
    for (const item of asArray(rec["responses"])) {
        responses.push(parseUpdateValuesResult(item));
    }
    return {
        spreadsheetId: asString(rec["spreadsheetId"]),
        totalUpdatedRows: asNum(rec["totalUpdatedRows"], 0),
        totalUpdatedColumns: asNum(rec["totalUpdatedColumns"], 0),
        totalUpdatedCells: asNum(rec["totalUpdatedCells"], 0),
        totalUpdatedSheets: asNum(rec["totalUpdatedSheets"], 0),
        responses: responses,
    };
}

export function parseAppendValuesResult(raw: unknown): AppendValuesResult {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    return {
        spreadsheetId: asString(rec["spreadsheetId"]),
        tableRange: asString(rec["tableRange"]),
        updates: parseUpdateValuesResult(rec["updates"]),
    };
}

export function parseClearValuesResult(raw: unknown): ClearValuesResult {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    return {
        spreadsheetId: asString(rec["spreadsheetId"]),
        clearedRange: asString(rec["clearedRange"]),
    };
}

export function parseBatchClearValuesResult(raw: unknown): BatchClearValuesResult {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const clearedRanges: string[] = [];
    for (const item of asArray(rec["clearedRanges"])) {
        if (typeof item === "string") clearedRanges.push(item);
    }
    return {
        spreadsheetId: asString(rec["spreadsheetId"]),
        clearedRanges: clearedRanges,
    };
}

export function parseBatchUpdateResult(raw: unknown): BatchUpdateResult {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const replies: UpdateReply[] = [];
    for (const item of asArray(rec["replies"])) {
        replies.push(parseReply(item));
    }
    const out: BatchUpdateResult = {
        spreadsheetId: asString(rec["spreadsheetId"]),
        replies: replies,
    };
    if (asRecord(rec["updatedSpreadsheet"]) !== null) {
        out.updatedSpreadsheet = parseSpreadsheet(rec["updatedSpreadsheet"]);
    }
    const commentUpdateState = parseCommentUpdateState(typeof rec["commentUpdateState"] === "string" ? rec["commentUpdateState"] : undefined);
    if (commentUpdateState !== undefined) {
        out.commentUpdateState = commentUpdateState;
    }
    return out;
}

// ---------------------------------------------------------------------------
// Sheet, grid, and cell parsers
// ---------------------------------------------------------------------------

function parseSheet(raw: unknown): Sheet {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const data: GridData[] = [];
    for (const grid of asArray(rec["data"])) {
        data.push(parseGridData(grid));
    }
    const merges: GridRange[] = [];
    for (const m of asArray(rec["merges"])) {
        merges.push(parseGridRange(m));
    }
    const conditionalFormats: ConditionalFormatRule[] = [];
    for (const cf of asArray(rec["conditionalFormats"])) {
        conditionalFormats.push(parseConditionalFormatRule(cf));
    }
    const filterViews: FilterView[] = [];
    for (const fv of asArray(rec["filterViews"])) {
        filterViews.push(parseFilterView(fv));
    }
    const protectedRanges: ProtectedRange[] = [];
    for (const pr of asArray(rec["protectedRanges"])) {
        protectedRanges.push(parseProtectedRange(pr));
    }
    const charts: EmbeddedChart[] = [];
    for (const ch of asArray(rec["charts"])) {
        charts.push(parseEmbeddedChart(ch));
    }
    const properties = parseSheetProperties(rec["properties"]);
    const sheet: Sheet = {
        properties: properties,
        data: data,
        merges: merges,
        conditionalFormats: conditionalFormats,
        filterViews: filterViews,
        protectedRanges: protectedRanges,
        charts: charts,
        commentAnchors: parseCommentAnchors(rec["commentAnchors"], properties.sheetId),
    };
    if (asRecord(rec["basicFilter"]) !== null) {
        sheet.basicFilter = parseBasicFilter(rec["basicFilter"]);
    }
    return sheet;
}

function parseSheetProperties(raw: unknown): SheetProperties {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: SheetProperties = {
        sheetId: asNum(rec["sheetId"], 0),
        title: asString(rec["title"]),
        index: asNum(rec["index"], 0),
        sheetType: asString(rec["sheetType"]) || "GRID",
        hidden: rec["hidden"] === true,
        rightToLeft: rec["rightToLeft"] === true,
    };
    const gp = asRecord(rec["gridProperties"]);
    if (gp !== null) {
        const gridProps: GridProperties = {
            rowCount: asNum(gp["rowCount"], 0),
            columnCount: asNum(gp["columnCount"], 0),
            frozenRowCount: asNum(gp["frozenRowCount"], 0),
            frozenColumnCount: asNum(gp["frozenColumnCount"], 0),
            hideGridlines: gp["hideGridlines"] === true,
        };
        out.gridProperties = gridProps;
    }
    const tabColor = parseColorStyleOrColor(rec["tabColorStyle"], rec["tabColor"]);
    if (tabColor !== undefined) out.tabColor = tabColor;
    return out;
}

function parseGridData(raw: unknown): GridData {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const rowData: RowData[] = [];
    for (const r of asArray(rec["rowData"])) {
        const rowRec = asRecord(r);
        const cells: CellData[] = [];
        if (rowRec !== null) {
            for (const c of asArray(rowRec["values"])) {
                cells.push(parseCellData(c));
            }
        }
        rowData.push({ values: cells });
    }
    return {
        startRow: asNum(rec["startRow"], 0),
        startColumn: asNum(rec["startColumn"], 0),
        rowData: rowData,
    };
}

function parseCellData(raw: unknown): CellData {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: CellData = {};
    if (asRecord(rec["userEnteredValue"]) !== null) {
        out.userEnteredValue = parseExtendedValue(rec["userEnteredValue"]);
    }
    if (asRecord(rec["effectiveValue"]) !== null) {
        out.effectiveValue = parseExtendedValue(rec["effectiveValue"]);
    }
    if (typeof rec["formattedValue"] === "string") {
        out.formattedValue = rec["formattedValue"];
    }
    if (asRecord(rec["userEnteredFormat"]) !== null) {
        out.userEnteredFormat = parseCellFormat(rec["userEnteredFormat"]);
    }
    if (asRecord(rec["effectiveFormat"]) !== null) {
        out.effectiveFormat = parseCellFormat(rec["effectiveFormat"]);
    }
    if (typeof rec["hyperlink"] === "string") {
        out.hyperlink = rec["hyperlink"];
    }
    if (typeof rec["note"] === "string") {
        out.note = rec["note"];
    }
    if (asRecord(rec["dataValidation"]) !== null) {
        out.dataValidation = parseDataValidationRule(rec["dataValidation"]);
    }
    return out;
}

function parseExtendedValue(raw: unknown): ExtendedValue {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: ExtendedValue = {};
    if (typeof rec["numberValue"] === "number") out.numberValue = rec["numberValue"];
    if (typeof rec["stringValue"] === "string") out.stringValue = rec["stringValue"];
    if (typeof rec["boolValue"] === "boolean") out.boolValue = rec["boolValue"];
    if (typeof rec["formulaValue"] === "string") out.formulaValue = rec["formulaValue"];
    const errRec = asRecord(rec["errorValue"]);
    if (errRec !== null) {
        const err: ErrorValue = {
            type: asString(errRec["type"]),
            message: asString(errRec["message"]),
        };
        out.errorValue = err;
    }
    return out;
}

function parseCellFormat(raw: unknown): CellFormat {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: CellFormat = {};
    const nf = asRecord(rec["numberFormat"]);
    if (nf !== null) {
        const parsedNf: NumberFormat = { type: asString(nf["type"]) };
        if (typeof nf["pattern"] === "string") parsedNf.pattern = nf["pattern"];
        out.numberFormat = parsedNf;
    }
    const bg = parseColorStyleOrColor(rec["backgroundColorStyle"], rec["backgroundColor"]);
    if (bg !== undefined) out.backgroundColor = bg;
    const borders = asRecord(rec["borders"]);
    if (borders !== null) out.borders = parseBorders(borders);
    const pad = asRecord(rec["padding"]);
    if (pad !== null) out.padding = parsePadding(pad);
    if (typeof rec["horizontalAlignment"] === "string") out.horizontalAlignment = rec["horizontalAlignment"];
    if (typeof rec["verticalAlignment"] === "string") out.verticalAlignment = rec["verticalAlignment"];
    if (typeof rec["wrapStrategy"] === "string") out.wrapStrategy = rec["wrapStrategy"];
    const tf = asRecord(rec["textFormat"]);
    if (tf !== null) out.textFormat = parseTextFormat(tf);
    return out;
}

function parseBorders(rec: Record<string, unknown>): Borders {
    const out: Borders = {};
    const top = parseBorder(rec["top"]);
    if (top !== undefined) out.top = top;
    const bottom = parseBorder(rec["bottom"]);
    if (bottom !== undefined) out.bottom = bottom;
    const left = parseBorder(rec["left"]);
    if (left !== undefined) out.left = left;
    const right = parseBorder(rec["right"]);
    if (right !== undefined) out.right = right;
    return out;
}

function parseBorder(raw: unknown): Border | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const style = parseBorderStyle(asString(rec["style"]));
    if (style === undefined) return undefined;
    const out: Border = { style: style };
    const color = parseColorStyleOrColor(rec["colorStyle"], rec["color"]);
    if (color !== undefined) out.color = color;
    return out;
}

function parseBorderStyle(raw: string): BorderStyle | undefined {
    for (const valid of VALID_BORDER_STYLES) {
        if (valid === raw) return valid;
    }
    return undefined;
}

function parsePadding(rec: Record<string, unknown>): Padding {
    const out: Padding = {};
    if (typeof rec["top"] === "number") out.top = rec["top"];
    if (typeof rec["right"] === "number") out.right = rec["right"];
    if (typeof rec["bottom"] === "number") out.bottom = rec["bottom"];
    if (typeof rec["left"] === "number") out.left = rec["left"];
    return out;
}

function parseTextFormat(rec: Record<string, unknown>): TextFormat {
    const out: TextFormat = {};
    const fg = parseColorStyleOrColor(rec["foregroundColorStyle"], rec["foregroundColor"]);
    if (fg !== undefined) out.foregroundColor = fg;
    if (typeof rec["fontFamily"] === "string") out.fontFamily = rec["fontFamily"];
    if (typeof rec["fontSize"] === "number") out.fontSize = rec["fontSize"];
    if (typeof rec["bold"] === "boolean") out.bold = rec["bold"];
    if (typeof rec["italic"] === "boolean") out.italic = rec["italic"];
    if (typeof rec["strikethrough"] === "boolean") out.strikethrough = rec["strikethrough"];
    if (typeof rec["underline"] === "boolean") out.underline = rec["underline"];
    const link = asRecord(rec["link"]);
    if (link !== null && typeof link["uri"] === "string") out.linkUri = link["uri"];
    return out;
}

// ---------------------------------------------------------------------------
// Rules, filters, named ranges, charts, and replies (helpers below callers)
// ---------------------------------------------------------------------------

function parseReply(raw: unknown): UpdateReply {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const addSheet = asRecord(rec["addSheet"]);
    if (addSheet !== null) {
        return { kind: "addSheet", properties: parseSheetProperties(addSheet["properties"]) };
    }
    const dupSheet = asRecord(rec["duplicateSheet"]);
    if (dupSheet !== null) {
        return { kind: "duplicateSheet", properties: parseSheetProperties(dupSheet["properties"]) };
    }
    const addNamed = asRecord(rec["addNamedRange"]);
    if (addNamed !== null) {
        return { kind: "addNamedRange", namedRange: parseNamedRange(addNamed["namedRange"]) };
    }
    const addFilter = asRecord(rec["addFilterView"]);
    if (addFilter !== null) {
        return { kind: "addFilterView", filter: parseFilterView(addFilter["filter"]) };
    }
    const addProt = asRecord(rec["addProtectedRange"]);
    if (addProt !== null) {
        return { kind: "addProtectedRange", protectedRange: parseProtectedRange(addProt["protectedRange"]) };
    }
    const addChart = asRecord(rec["addChart"]);
    if (addChart !== null) {
        return { kind: "addChart", chart: parseEmbeddedChart(addChart["chart"]) };
    }
    const findReplace = asRecord(rec["findReplace"]);
    if (findReplace !== null) {
        return {
            kind: "findReplace",
            valuesChanged: asNum(findReplace["valuesChanged"], 0),
            formulasChanged: asNum(findReplace["formulasChanged"], 0),
            rowsChanged: asNum(findReplace["rowsChanged"], 0),
            sheetsChanged: asNum(findReplace["sheetsChanged"], 0),
            occurrencesChanged: asNum(findReplace["occurrencesChanged"], 0),
        };
    }
    const delDup = asRecord(rec["deleteDuplicates"]);
    if (delDup !== null) {
        return { kind: "deleteDuplicates", duplicatesRemovedCount: asNum(delDup["duplicatesRemovedCount"], 0) };
    }
    const trimWs = asRecord(rec["trimWhitespace"]);
    if (trimWs !== null) {
        return { kind: "trimWhitespace", cellsChangedCount: asNum(trimWs["cellsChangedCount"], 0) };
    }
    const insertComment = asRecord(rec["insertComment"]);
    if (insertComment !== null) {
        const thread = parseCommentThread(insertComment["commentThread"]);
        if (thread !== null && thread.commentId.length > 0) {
            return { kind: "insertComment", commentThread: thread };
        }
        return { kind: "empty" };
    }
    const addReply = asRecord(rec["addCommentReply"]);
    if (addReply !== null) {
        const postRec = asRecord(addReply["post"]);
        if (postRec !== null) {
            const post = parseCommentPost(postRec);
            if (post.postId.length > 0) return { kind: "addCommentReply", post: post };
        }
        return { kind: "empty" };
    }
    return { kind: "empty" };
}

// ---------------------------------------------------------------------------
// Native comment parsing (helpers follow below their callers)
// ---------------------------------------------------------------------------

function parseCommentAnchors(raw: unknown, defaultSheetId: number): CommentAnchor[] {
    const out: CommentAnchor[] = [];
    for (const item of asArray(raw)) {
        const entry = asRecord(item);
        if (entry === null) continue;
        const anchorId = asString(entry["anchorId"]);
        if (anchorId.length === 0) continue;
        const rangeRec = asRecord(entry["range"]);
        if (rangeRec === null) continue;
        const range = parseGridRange(rangeRec);
        if (typeof rangeRec["sheetId"] !== "number" || !Number.isFinite(rangeRec["sheetId"])) {
            range.sheetId = defaultSheetId;
        }
        out.push({
            anchorId: anchorId,
            range: range,
        });
    }
    return out;
}

function parseCommentThread(raw: unknown): CommentThread | null {
    const rec = asRecord(raw);
    if (rec === null) return null;
    const status: CommentThreadStatus = asString(rec["status"]) === "RESOLVED" ? "RESOLVED" : "OPEN";
    const replies: CommentPost[] = [];
    for (const item of asArray(rec["replies"])) {
        const replyRec = asRecord(item);
        if (replyRec !== null) replies.push(parseCommentPost(replyRec));
    }
    return {
        commentId: asString(rec["commentId"]),
        anchorId: asString(rec["anchorId"]),
        plainTextQuote: asString(rec["plainTextQuote"]),
        status: status,
        headPost: parseCommentPost(rec["headPost"]),
        replies: replies,
    };
}

function parseCommentPost(raw: unknown): CommentPost {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const post: CommentPost = {
        postId: asString(rec["postId"]),
        content: asString(rec["content"]),
        contentHtml: asString(rec["contentHtml"]),
        author: parsePostAuthor(rec["author"]),
        createTime: asString(rec["createTime"]),
        updateTime: asString(rec["updateTime"]),
        deleted: rec["deleted"] === true,
        fromImportedSpreadsheet: rec["fromImportedSpreadsheet"] === true,
        fromCopiedSpreadsheet: rec["fromCopiedSpreadsheet"] === true,
    };
    const rawAction = asString(rec["commentAction"]);
    if (rawAction === "RESOLVE" || rawAction === "REOPEN") {
        post.commentAction = rawAction;
    }
    if (typeof rec["assigneeEmail"] === "string") {
        post.assigneeEmail = rec["assigneeEmail"];
    }
    return post;
}

function parsePostAuthor(raw: unknown): PostAuthor {
    const rec = asRecord(raw);
    if (rec === null) {
        return { displayName: "", anonymous: false, me: false };
    }
    const author: PostAuthor = {
        displayName: asString(rec["displayName"]),
        anonymous: rec["anonymous"] === true,
        me: rec["me"] === true,
    };
    if (typeof rec["user"] === "string") author.user = rec["user"];
    return author;
}

function parseCommentUpdateState(raw: string | undefined): CommentUpdateState | undefined {
    if (
        raw === "COMMENT_UPDATE_STATE_UNSPECIFIED"
        || raw === "NO_UPDATES_REQUESTED"
        || raw === "ALL_SAVED"
        || raw === "ALL_FAILED_UNKNOWN_REASON"
    ) {
        return raw;
    }
    return undefined;
}

// ---------------------------------------------------------------------------
// Ranges, filters, rules, and charts
// ---------------------------------------------------------------------------

function parseNamedRange(raw: unknown): NamedRange {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    return {
        namedRangeId: asString(rec["namedRangeId"]),
        name: asString(rec["name"]),
        range: parseGridRange(rec["range"]),
    };
}

function parseDataValidationRule(raw: unknown): DataValidationRule {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: DataValidationRule = {
        condition: parseBooleanCondition(rec["condition"]),
    };
    if (typeof rec["inputMessage"] === "string") out.inputMessage = rec["inputMessage"];
    if (typeof rec["strict"] === "boolean") out.strict = rec["strict"];
    if (typeof rec["showCustomUi"] === "boolean") out.showCustomUi = rec["showCustomUi"];
    return out;
}

function parseBasicFilter(raw: unknown): BasicFilter {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: BasicFilter = { range: parseGridRange(rec["range"]) };
    const sortSpecs = parseSortSpecs(rec["sortSpecs"]);
    if (sortSpecs !== undefined) out.sortSpecs = sortSpecs;
    const criteria = parseFilterCriteriaMap(rec["criteria"], rec["filterSpecs"]);
    if (criteria !== undefined) out.criteria = criteria;
    return out;
}

function parseFilterView(raw: unknown): FilterView {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: FilterView = {
        filterViewId: asNum(rec["filterViewId"], 0),
        title: asString(rec["title"]),
        range: parseGridRange(rec["range"]),
    };
    const sortSpecs = parseSortSpecs(rec["sortSpecs"]);
    if (sortSpecs !== undefined) out.sortSpecs = sortSpecs;
    const criteria = parseFilterCriteriaMap(rec["criteria"], rec["filterSpecs"]);
    if (criteria !== undefined) out.criteria = criteria;
    return out;
}

function parseConditionalFormatRule(raw: unknown): ConditionalFormatRule {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const ranges: GridRange[] = [];
    for (const r of asArray(rec["ranges"])) {
        ranges.push(parseGridRange(r));
    }
    const out: ConditionalFormatRule = { ranges: ranges };
    const boolRule = asRecord(rec["booleanRule"]);
    if (boolRule !== null) {
        if (asRecord(boolRule["condition"]) !== null) {
            out.booleanCondition = parseBooleanCondition(boolRule["condition"]);
        }
        if (asRecord(boolRule["format"]) !== null) {
            out.booleanFormat = parseCellFormat(boolRule["format"]);
        }
    }
    return out;
}

function parseProtectedRange(raw: unknown): ProtectedRange {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const editors = asRecord(rec["editors"]);
    const editorUsers: string[] = [];
    const editorGroups: string[] = [];
    if (editors !== null) {
        for (const u of asArray(editors["users"])) {
            if (typeof u === "string") editorUsers.push(u);
        }
        for (const g of asArray(editors["groups"])) {
            if (typeof g === "string") editorGroups.push(g);
        }
    }
    const out: ProtectedRange = {
        protectedRangeId: asNum(rec["protectedRangeId"], 0),
        range: parseGridRange(rec["range"]),
        warningOnly: rec["warningOnly"] === true,
        editorUsers: editorUsers,
        editorGroups: editorGroups,
    };
    if (typeof rec["namedRangeId"] === "string") out.namedRangeId = rec["namedRangeId"];
    if (typeof rec["description"] === "string") out.description = rec["description"];
    return out;
}

function parseEmbeddedChart(raw: unknown): EmbeddedChart {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const spec: Record<string, unknown> = asRecord(rec["spec"]) ?? {};
    const basicChart = asRecord(spec["basicChart"]);
    let chartType = "";
    if (basicChart !== null) {
        chartType = asString(basicChart["chartType"]);
    } else if (asRecord(spec["pieChart"]) !== null) {
        chartType = "PIE";
    }
    const out: EmbeddedChart = {
        chartId: asNum(rec["chartId"], 0),
        title: asString(spec["title"]),
        chartType: chartType,
    };
    const pos = asRecord(rec["position"]);
    const overlay = pos !== null ? asRecord(pos["overlayPosition"]) : null;
    const anchor = overlay !== null ? asRecord(overlay["anchorCell"]) : null;
    if (anchor !== null) {
        out.anchorSheetId = asNum(anchor["sheetId"], 0);
        out.anchorRowIndex = asNum(anchor["rowIndex"], 0);
        out.anchorColumnIndex = asNum(anchor["columnIndex"], 0);
    }
    return out;
}

function parseGridRange(raw: unknown): GridRange {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: GridRange = { sheetId: asNum(rec["sheetId"], 0) };
    if (typeof rec["startRowIndex"] === "number") out.startRowIndex = rec["startRowIndex"];
    if (typeof rec["endRowIndex"] === "number") out.endRowIndex = rec["endRowIndex"];
    if (typeof rec["startColumnIndex"] === "number") out.startColumnIndex = rec["startColumnIndex"];
    if (typeof rec["endColumnIndex"] === "number") out.endColumnIndex = rec["endColumnIndex"];
    return out;
}

function parseSortSpecs(raw: unknown): SortSpec[] | undefined {
    const arr = asArray(raw);
    if (arr.length === 0) return undefined;
    const specs: SortSpec[] = [];
    for (const item of arr) {
        const rec = asRecord(item);
        if (rec === null) continue;
        const spec: SortSpec = { dimensionIndex: asNum(rec["dimensionIndex"], 0) };
        const order = asString(rec["sortOrder"]);
        if (order === "ASCENDING" || order === "DESCENDING") spec.sortOrder = order as SortOrder;
        specs.push(spec);
    }
    return specs;
}

function parseFilterCriteriaMap(rawCriteria: unknown, rawFilterSpecs: unknown): Record<string, FilterCriteria> | undefined {
    const rec = asRecord(rawCriteria);
    if (rec !== null) {
        const keys = Object.keys(rec);
        if (keys.length > 0) {
            const out: Record<string, FilterCriteria> = {};
            for (const key of keys) {
                const entry = asRecord(rec[key]);
                if (entry !== null) out[key] = parseFilterCriteriaEntry(entry);
            }
            if (Object.keys(out).length > 0) return out;
        }
    }
    const specs = asArray(rawFilterSpecs);
    if (specs.length > 0) {
        const out: Record<string, FilterCriteria> = {};
        for (const item of specs) {
            const specRec = asRecord(item);
            if (specRec === null) continue;
            const colIdx = specRec["columnIndex"];
            const fcRec = asRecord(specRec["filterCriteria"]);
            if (typeof colIdx === "number" && Number.isSafeInteger(colIdx) && colIdx >= 0 && fcRec !== null) {
                out[colIdx.toString()] = parseFilterCriteriaEntry(fcRec);
            }
        }
        if (Object.keys(out).length > 0) return out;
    }
    return undefined;
}

function parseFilterCriteriaEntry(entry: Record<string, unknown>): FilterCriteria {
    const fc: FilterCriteria = {};
    const hidden = asArray(entry["hiddenValues"]);
    if (hidden.length > 0) {
        const vals: string[] = [];
        for (const h of hidden) {
            if (typeof h === "string") vals.push(h);
        }
        fc.hiddenValues = vals;
    }
    if (asRecord(entry["condition"]) !== null) {
        fc.condition = parseBooleanCondition(entry["condition"]);
    }
    return fc;
}

function parseBooleanCondition(raw: unknown): BooleanCondition {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const out: BooleanCondition = {
        type: parseConditionType(asString(rec["type"])),
    };
    const rawValues = asArray(rec["values"]);
    if (rawValues.length > 0) {
        const values: ConditionValue[] = [];
        for (const item of rawValues) {
            const vRec = asRecord(item);
            if (vRec === null) continue;
            const cv: ConditionValue = {};
            if (typeof vRec["userEnteredValue"] === "string") cv.userEnteredValue = vRec["userEnteredValue"];
            if (typeof vRec["relativeDate"] === "string") cv.relativeDate = vRec["relativeDate"];
            values.push(cv);
        }
        out.values = values;
    }
    return out;
}

function parseConditionType(raw: string): ConditionType {
    for (const valid of VALID_CONDITION_TYPES) {
        if (valid === raw) return valid;
    }
    return "CUSTOM_FORMULA";
}

// ---------------------------------------------------------------------------
// Color & primitive JSON helpers
// ---------------------------------------------------------------------------

function parseColorStyleOrColor(styleRaw: unknown, legacyRaw: unknown): ColorHex | undefined {
    const styleRec = asRecord(styleRaw);
    if (styleRec !== null) {
        const rgb = asRecord(styleRec["rgbColor"]);
        if (rgb !== null) return rgbRecordToHex(rgb);
    }
    const legacyRec = asRecord(legacyRaw);
    if (legacyRec !== null) {
        return rgbRecordToHex(legacyRec);
    }
    return undefined;
}

function rgbRecordToHex(rgb: Record<string, unknown>): ColorHex {
    // Proto3 omits zero RGB channels (`{}` represents black `#000000`).
    const r = clampByte(asNum(rgb["red"], 0) * 255);
    const g = clampByte(asNum(rgb["green"], 0) * 255);
    const b = clampByte(asNum(rgb["blue"], 0) * 255);
    return "#" + toHex2(r) + toHex2(g) + toHex2(b);
}

function clampByte(n: number): number {
    const rounded = Math.round(n);
    if (rounded < 0) return 0;
    if (rounded > 255) return 255;
    return rounded;
}

function toHex2(n: number): string {
    const s = n.toString(16);
    return s.length < 2 ? "0" + s : s;
}

function parseCellValue(raw: unknown): CellValue {
    if (raw === null || raw === undefined) return null;
    if (typeof raw === "string" || typeof raw === "number" || typeof raw === "boolean") return raw;
    return String(raw);
}

function asRecord(v: unknown): Record<string, unknown> | null {
    if (v === null || v === undefined || typeof v !== "object" || Array.isArray(v)) return null;
    return v as Record<string, unknown>;
}

function asArray(v: unknown): unknown[] {
    return Array.isArray(v) ? v : [];
}

function asString(v: unknown): string {
    return typeof v === "string" ? v : "";
}

function asNum(v: unknown, fallback: number): number {
    return typeof v === "number" && Number.isFinite(v) ? v : fallback;
}
