import { parse } from "submilli:url";
import { validationError } from "./errors";
import {
    AddCommentReplyUpdate,
    BasicChartSpecInput,
    BasicFilter,
    BooleanCondition,
    Border,
    Borders,
    CellFormatPatch,
    CellInput,
    CellValue,
    ChartPositionInput,
    ColorHex,
    CommentAction,
    CommentsViewMode,
    DataValidationRule,
    DateTimeRenderOption,
    DeleteCommentReplyUpdate,
    DeleteCommentUpdate,
    Dimension,
    DimensionPropertiesPatch,
    DimensionRange,
    FilterCriteria,
    GetSpreadsheetOptions,
    GridCoordinate,
    GridRange,
    InitialSheetSpec,
    InsertDataOption,
    Padding,
    SheetPropertiesPatch,
    SheetUpdate,
    SortSpec,
    SpreadsheetPropertiesPatch,
    TextFormatPatch,
    UpdateCommentPostUpdate,
    ValueInputOption,
    ValueRangeInput,
    ValueRenderOption,
} from "./types";

const SPREADSHEET_ID_PATTERN = /^[A-Za-z0-9_-]+$/;
const DIGITS_PATTERN = /^\d+$/;
const HEX_LONG = /^#[0-9a-fA-F]{6}$/;
const HEX_SHORT = /^#[0-9a-fA-F]{3}$/;
const MAX_COMMENT_UTF8_BYTES = 2048;

const VALID_DIMENSIONS: Dimension[] = ["ROWS", "COLUMNS"];
const VALID_VALUE_INPUT: ValueInputOption[] = ["RAW", "USER_ENTERED"];
const VALID_VALUE_RENDER: ValueRenderOption[] = ["FORMATTED_VALUE", "UNFORMATTED_VALUE", "FORMULA"];
const VALID_DATE_RENDER: DateTimeRenderOption[] = ["SERIAL_NUMBER", "FORMATTED_STRING"];
const VALID_INSERT_DATA: InsertDataOption[] = ["OVERWRITE", "INSERT_ROWS"];
const VALID_COMMENTS_MODES: CommentsViewMode[] = [
    "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS",
    "COMMENTS_VIEW_MODE_OMITTED",
    "COMMENTS_VIEW_MODE_INCLUDED",
];
const VALID_COMMENT_ACTIONS: CommentAction[] = ["RESOLVE", "REOPEN"];

interface EncodedPatch {
    body: Record<string, unknown>;
    fields: string[];
}

// ---------------------------------------------------------------------------
// Public normalization & top-level encoders (helpers follow below callers)
// ---------------------------------------------------------------------------

// Normalize either a raw Google Spreadsheet ID or a `https://docs.google.com/spreadsheets/d/<id>/...` URL
// into a canonical spreadsheet ID suitable for capability checks and REST paths.
export function normalizeSpreadsheetId(ref: string): string {
    const trimmed = ref.trim();
    if (trimmed.length === 0) {
        throw validationError("invalid_spreadsheet_id", "Spreadsheet ID or URL cannot be empty");
    }
    if (trimmed.includes("://")) {
        const parsed = parseUrlOrThrow(trimmed, "invalid_spreadsheet_id", "Invalid Google Sheets URL: " + JSON.stringify(ref));
        if (parsed.protocol.toLowerCase() !== "https" || parsed.host.toLowerCase() !== "docs.google.com") {
            throw validationError("invalid_spreadsheet_id", "Expected an https://docs.google.com/spreadsheets/d/<id> URL");
        }
        if (parsed.port !== undefined) {
            throw validationError("invalid_spreadsheet_id", "Google Sheets URL must not specify a non-default port");
        }
        const extracted = extractSheetsPathId(parsed.path);
        if (extracted === null) {
            throw validationError("invalid_spreadsheet_id", "Could not extract spreadsheet ID from URL: " + JSON.stringify(ref));
        }
        return extracted;
    }
    if (!SPREADSHEET_ID_PATTERN.test(trimmed)) {
        throw validationError("invalid_spreadsheet_id", "Invalid Google Spreadsheet ID: " + JSON.stringify(ref));
    }
    return trimmed;
}

export function requireRange(range: string, label: string = "range"): string {
    const clean = requireNonEmpty(range, label);
    const trimmed = clean.trim();
    // Reject path dot-segments before URL interpolation so `submilli:http` never throws raw TypeError.
    if (trimmed === "." || trimmed === "..") {
        throw validationError("invalid_range", label + " cannot be a path dot-segment: " + JSON.stringify(range));
    }
    return clean;
}

export function validateDimension(dim: Dimension): Dimension {
    if (!VALID_DIMENSIONS.includes(dim)) {
        throw validationError("invalid_input", "Unsupported majorDimension: " + JSON.stringify(dim));
    }
    return dim;
}

export function validateValueInputOption(opt: ValueInputOption): ValueInputOption {
    if (!VALID_VALUE_INPUT.includes(opt)) {
        throw validationError("invalid_input", "Unsupported valueInputOption: " + JSON.stringify(opt));
    }
    return opt;
}

export function validateCommentsViewMode(mode: CommentsViewMode): CommentsViewMode {
    if (!VALID_COMMENTS_MODES.includes(mode)) {
        throw validationError("invalid_input", "Unsupported commentsViewMode: " + JSON.stringify(mode));
    }
    return mode;
}

export function resolveCommentsViewMode(options: Readonly<GetSpreadsheetOptions>): CommentsViewMode | undefined {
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
    return commentsViewMode;
}

export function validateValueRenderOption(opt: ValueRenderOption): ValueRenderOption {
    if (!VALID_VALUE_RENDER.includes(opt)) {
        throw validationError("invalid_input", "Unsupported valueRenderOption: " + JSON.stringify(opt));
    }
    return opt;
}

export function validateDateTimeRenderOption(opt: DateTimeRenderOption): DateTimeRenderOption {
    if (!VALID_DATE_RENDER.includes(opt)) {
        throw validationError("invalid_input", "Unsupported dateTimeRenderOption: " + JSON.stringify(opt));
    }
    return opt;
}

export function validateInsertDataOption(opt: InsertDataOption): InsertDataOption {
    if (!VALID_INSERT_DATA.includes(opt)) {
        throw validationError("invalid_input", "Unsupported insertDataOption: " + JSON.stringify(opt));
    }
    return opt;
}

export function encodeColorStyle(input: ColorHex, label: string): Record<string, unknown> {
    return colorStyleApi(input, label);
}

export function encodeValuesGrid(values: readonly (readonly CellValue[])[], label: string = "values"): CellValue[][] {
    const out: CellValue[][] = [];
    for (let r = 0; r < values.length; r += 1) {
        const row = values[r];
        const outRow: CellValue[] = [];
        for (let c = 0; c < row.length; c += 1) {
            const cell = row[c];
            if (typeof cell === "number" && !Number.isFinite(cell)) {
                throw validationError("invalid_input", label + " contains a non-finite number");
            }
            outRow.push(cell === undefined ? null : cell);
        }
        out.push(outRow);
    }
    return out;
}

export function encodeValueRangeInput(entry: Readonly<ValueRangeInput>): Record<string, unknown> {
    const range = requireRange(entry.range, "data[].range");
    const out: Record<string, unknown> = {
        range: range,
        values: encodeValuesGrid(entry.values, "data[].values"),
    };
    if (entry.majorDimension !== undefined) {
        out["majorDimension"] = validateDimension(entry.majorDimension);
    }
    return out;
}

export function validateInitialSheets(sheets: readonly Readonly<InitialSheetSpec>[]): void {
    const seen = new Set<string>();
    for (const spec of sheets) {
        const title = requireNonEmpty(spec.title, "sheets[].title");
        const key = title.toLowerCase();
        if (seen.has(key)) {
            throw validationError("invalid_input", "Duplicate sheet title in createSpreadsheet: " + JSON.stringify(title));
        }
        seen.add(key);
        if (spec.tabColor !== undefined) {
            colorStyleApi(spec.tabColor, "sheets[].tabColor");
        }
        if (spec.headerBackground !== undefined) {
            colorStyleApi(spec.headerBackground, "sheets[].headerBackground");
        }
        if (spec.valueInputOption !== undefined) {
            validateValueInputOption(spec.valueInputOption);
        }
        if (spec.rows !== undefined) {
            encodeValuesGrid(spec.rows, "sheets[].rows");
        }
    }
}

export function encodeUpdate(update: Readonly<SheetUpdate>): Record<string, unknown> {
    const s = encodeSpreadsheetAndSheetUpdate(update);
    if (s !== null) return s;
    const c = encodeCellAndFormatUpdate(update);
    if (c !== null) return c;
    const d = encodeDimensionAndRangeUpdate(update);
    if (d !== null) return d;
    const f = encodeDataAndFilterUpdate(update);
    if (f !== null) return f;
    const r = encodeRuleAndChartUpdate(update);
    if (r !== null) return r;
    const cm = encodeCommentUpdate(update);
    if (cm !== null) return cm;
    throw validationError("invalid_input", "Unsupported SheetUpdate kind");
}

// ---------------------------------------------------------------------------
// Category encoders (kept compact so WasmGC functions stay well within local limits)
// ---------------------------------------------------------------------------

function encodeSpreadsheetAndSheetUpdate(update: Readonly<SheetUpdate>): Record<string, unknown> | null {
    if (update.kind === "updateSpreadsheetProperties") {
        const encoded = encodeSpreadsheetPropertiesPatch(update.properties);
        return {
            updateSpreadsheetProperties: {
                properties: encoded.body,
                fields: requireNonEmptyMask(encoded.fields, "updateSpreadsheetProperties.properties"),
            },
        };
    }
    if (update.kind === "addSheet") {
        const props: Record<string, unknown> = { title: requireNonEmpty(update.title, "addSheet.title") };
        if (update.index !== undefined) props["index"] = requireNonNegInt(update.index, "addSheet.index");
        if (update.sheetId !== undefined) props["sheetId"] = requireNonNegInt(update.sheetId, "addSheet.sheetId");
        if (update.hidden !== undefined) props["hidden"] = update.hidden;
        if (update.rightToLeft !== undefined) props["rightToLeft"] = update.rightToLeft;
        if (update.tabColor !== undefined) props["tabColorStyle"] = colorStyleApi(update.tabColor, "addSheet.tabColor");
        const gp: Record<string, unknown> = {};
        if (update.rowCount !== undefined) gp["rowCount"] = requirePosInt(update.rowCount, "addSheet.rowCount");
        if (update.columnCount !== undefined) gp["columnCount"] = requirePosInt(update.columnCount, "addSheet.columnCount");
        if (update.frozenRowCount !== undefined) gp["frozenRowCount"] = requireNonNegInt(update.frozenRowCount, "addSheet.frozenRowCount");
        if (update.frozenColumnCount !== undefined) gp["frozenColumnCount"] = requireNonNegInt(update.frozenColumnCount, "addSheet.frozenColumnCount");
        if (Object.keys(gp).length > 0) props["gridProperties"] = gp;
        return { addSheet: { properties: props } };
    }
    if (update.kind === "deleteSheet") {
        return { deleteSheet: { sheetId: requireNonNegInt(update.sheetId, "deleteSheet.sheetId") } };
    }
    if (update.kind === "duplicateSheet") {
        const payload: Record<string, unknown> = {
            sourceSheetId: requireNonNegInt(update.sourceSheetId, "duplicateSheet.sourceSheetId"),
        };
        if (update.insertSheetIndex !== undefined) {
            payload["insertSheetIndex"] = requireNonNegInt(update.insertSheetIndex, "duplicateSheet.insertSheetIndex");
        }
        if (update.newSheetName !== undefined) {
            payload["newSheetName"] = requireNonEmpty(update.newSheetName, "duplicateSheet.newSheetName");
        }
        if (update.newSheetId !== undefined) {
            payload["newSheetId"] = requireNonNegInt(update.newSheetId, "duplicateSheet.newSheetId");
        }
        return { duplicateSheet: payload };
    }
    if (update.kind === "updateSheetProperties") {
        const sheetId = requireNonNegInt(update.sheetId, "updateSheetProperties.sheetId");
        const encoded = encodeSheetPropertiesPatch(sheetId, update.properties);
        return {
            updateSheetProperties: {
                properties: encoded.body,
                fields: requireNonEmptyMask(encoded.fields, "updateSheetProperties.properties"),
            },
        };
    }
    return null;
}

function encodeCellAndFormatUpdate(update: Readonly<SheetUpdate>): Record<string, unknown> | null {
    if (update.kind === "repeatCell") {
        const encoded = encodeCellInput(update.cell, "repeatCell.cell");
        return {
            repeatCell: {
                range: gridRangeApi(update.range, "repeatCell.range"),
                cell: encoded.body,
                fields: requireNonEmptyMask(encoded.fields, "repeatCell.cell"),
            },
        };
    }
    if (update.kind === "updateCells") {
        const hasStart = update.start !== undefined;
        const hasRange = update.range !== undefined;
        if (hasStart === hasRange) {
            throw validationError("invalid_input", "updateCells requires exactly one of start or range");
        }
        // Require a uniform field mask across cells in `updateCells` because Sheets applies one
        // `fields` mask to every cell and would otherwise clear omitted fields on sibling cells.
        const encodedRows = encodeCellRows(update.rows, "updateCells.rows", true);
        const payload: Record<string, unknown> = {
            rows: encodedRows.rows,
            fields: requireNonEmptyMask(encodedRows.fields, "updateCells.rows"),
        };
        if (update.start !== undefined) payload["start"] = gridCoordinateApi(update.start, "updateCells.start");
        if (update.range !== undefined) payload["range"] = gridRangeApi(update.range, "updateCells.range");
        return { updateCells: payload };
    }
    if (update.kind === "appendCells") {
        const encodedRows = encodeCellRows(update.rows, "appendCells.rows", false);
        return {
            appendCells: {
                sheetId: requireNonNegInt(update.sheetId, "appendCells.sheetId"),
                rows: encodedRows.rows,
                fields: requireNonEmptyMask(encodedRows.fields, "appendCells.rows"),
            },
        };
    }
    if (update.kind === "updateBorders") {
        const payload: Record<string, unknown> = { range: gridRangeApi(update.range, "updateBorders.range") };
        let count = 0;
        if (update.top !== undefined) { payload["top"] = borderApi(update.top, "updateBorders.top"); count += 1; }
        if (update.bottom !== undefined) { payload["bottom"] = borderApi(update.bottom, "updateBorders.bottom"); count += 1; }
        if (update.left !== undefined) { payload["left"] = borderApi(update.left, "updateBorders.left"); count += 1; }
        if (update.right !== undefined) { payload["right"] = borderApi(update.right, "updateBorders.right"); count += 1; }
        if (update.innerHorizontal !== undefined) { payload["innerHorizontal"] = borderApi(update.innerHorizontal, "updateBorders.innerHorizontal"); count += 1; }
        if (update.innerVertical !== undefined) { payload["innerVertical"] = borderApi(update.innerVertical, "updateBorders.innerVertical"); count += 1; }
        if (count === 0) {
            throw validationError("empty_patch", "updateBorders requires at least one border side");
        }
        return { updateBorders: payload };
    }
    if (update.kind === "mergeCells") {
        return {
            mergeCells: {
                range: gridRangeApi(update.range, "mergeCells.range"),
                mergeType: update.mergeType ?? "MERGE_ALL",
            },
        };
    }
    if (update.kind === "unmergeCells") {
        return { unmergeCells: { range: gridRangeApi(update.range, "unmergeCells.range") } };
    }
    if (update.kind === "copyPaste") {
        const payload: Record<string, unknown> = {
            source: gridRangeApi(update.source, "copyPaste.source"),
            destination: gridRangeApi(update.destination, "copyPaste.destination"),
            pasteType: update.pasteType ?? "PASTE_NORMAL",
        };
        if (update.pasteOrientation !== undefined) payload["pasteOrientation"] = update.pasteOrientation;
        return { copyPaste: payload };
    }
    if (update.kind === "cutPaste") {
        return {
            cutPaste: {
                source: gridRangeApi(update.source, "cutPaste.source"),
                destination: gridCoordinateApi(update.destination, "cutPaste.destination"),
                pasteType: update.pasteType ?? "PASTE_NORMAL",
            },
        };
    }
    if (update.kind === "autoFill") {
        const hasRange = update.range !== undefined;
        const hasSad = update.sourceAndDestination !== undefined;
        if (hasRange === hasSad) {
            throw validationError("invalid_input", "autoFill requires exactly one of range or sourceAndDestination");
        }
        const payload: Record<string, unknown> = {};
        if (update.useAlternateSeries !== undefined) payload["useAlternateSeries"] = update.useAlternateSeries;
        if (update.range !== undefined) {
            payload["range"] = gridRangeApi(update.range, "autoFill.range");
        } else if (update.sourceAndDestination !== undefined) {
            const sad = update.sourceAndDestination;
            if (!Number.isSafeInteger(sad.fillLength) || sad.fillLength === 0) {
                throw validationError("invalid_input", "autoFill.sourceAndDestination.fillLength must be a non-zero integer");
            }
            payload["sourceAndDestination"] = {
                source: gridRangeApi(sad.source, "autoFill.sourceAndDestination.source"),
                dimension: validateDimension(sad.dimension),
                fillLength: sad.fillLength,
            };
        }
        return { autoFill: payload };
    }
    if (update.kind === "pasteData") {
        const isHtml = update.html === true;
        const delimiter = update.delimiter;
        if (isHtml && delimiter !== undefined) {
            throw validationError("invalid_input", "pasteData cannot specify both html: true and delimiter");
        }
        if (!isHtml && delimiter === undefined) {
            throw validationError("invalid_input", "pasteData requires either html: true or a non-empty delimiter");
        }
        const payload: Record<string, unknown> = {
            coordinate: gridCoordinateApi(update.coordinate, "pasteData.coordinate"),
            data: update.data,
            type: update.type ?? "PASTE_NORMAL",
        };
        if (isHtml) {
            payload["html"] = true;
        } else if (delimiter !== undefined) {
            if (delimiter.length === 0) {
                throw validationError("invalid_input", "pasteData.delimiter cannot be empty");
            }
            payload["delimiter"] = delimiter;
        }
        return { pasteData: payload };
    }
    if (update.kind === "findReplace") {
        if (update.find.length === 0) {
            throw validationError("invalid_input", "findReplace.find cannot be empty");
        }
        const scopeCount = (update.range !== undefined ? 1 : 0)
            + (update.sheetId !== undefined ? 1 : 0)
            + (update.allSheets === true ? 1 : 0);
        if (scopeCount > 1) {
            throw validationError("invalid_input", "findReplace accepts at most one of range, sheetId, or allSheets: true");
        }
        const payload: Record<string, unknown> = {
            find: update.find,
            replacement: update.replacement,
        };
        if (update.matchCase !== undefined) payload["matchCase"] = update.matchCase;
        if (update.matchEntireCell !== undefined) payload["matchEntireCell"] = update.matchEntireCell;
        if (update.searchByRegex !== undefined) payload["searchByRegex"] = update.searchByRegex;
        if (update.includeFormulas !== undefined) payload["includeFormulas"] = update.includeFormulas;
        if (update.range !== undefined) {
            payload["range"] = gridRangeApi(update.range, "findReplace.range");
        } else if (update.sheetId !== undefined) {
            payload["sheetId"] = requireNonNegInt(update.sheetId, "findReplace.sheetId");
        } else {
            if (update.allSheets === false) {
                throw validationError("invalid_input", "findReplace requires range, sheetId, or allSheets: true");
            }
            payload["allSheets"] = true;
        }
        return { findReplace: payload };
    }
    return null;
}

function encodeDimensionAndRangeUpdate(update: Readonly<SheetUpdate>): Record<string, unknown> | null {
    if (update.kind === "insertDimension") {
        const payload: Record<string, unknown> = {
            range: dimensionRangeApi(update.range, "insertDimension.range", true),
        };
        if (update.inheritFromBefore !== undefined) payload["inheritFromBefore"] = update.inheritFromBefore;
        return { insertDimension: payload };
    }
    if (update.kind === "deleteDimension") {
        return { deleteDimension: { range: dimensionRangeApi(update.range, "deleteDimension.range", true) } };
    }
    if (update.kind === "appendDimension") {
        return {
            appendDimension: {
                sheetId: requireNonNegInt(update.sheetId, "appendDimension.sheetId"),
                dimension: validateDimension(update.dimension),
                length: requirePosInt(update.length, "appendDimension.length"),
            },
        };
    }
    if (update.kind === "moveDimension") {
        return {
            moveDimension: {
                source: dimensionRangeApi(update.source, "moveDimension.source", true),
                destinationIndex: requireNonNegInt(update.destinationIndex, "moveDimension.destinationIndex"),
            },
        };
    }
    if (update.kind === "updateDimensionProperties") {
        const encoded = encodeDimensionPropertiesPatch(update.properties);
        return {
            updateDimensionProperties: {
                range: dimensionRangeApi(update.range, "updateDimensionProperties.range", false),
                properties: encoded.body,
                fields: requireNonEmptyMask(encoded.fields, "updateDimensionProperties.properties"),
            },
        };
    }
    if (update.kind === "autoResizeDimensions") {
        return {
            autoResizeDimensions: {
                dimensions: dimensionRangeApi(update.dimensions, "autoResizeDimensions.dimensions", false),
            },
        };
    }
    if (update.kind === "insertRange") {
        return {
            insertRange: {
                range: gridRangeApi(update.range, "insertRange.range"),
                shiftDimension: validateDimension(update.shiftDimension),
            },
        };
    }
    if (update.kind === "deleteRange") {
        return {
            deleteRange: {
                range: gridRangeApi(update.range, "deleteRange.range"),
                shiftDimension: validateDimension(update.shiftDimension),
            },
        };
    }
    return null;
}

function encodeDataAndFilterUpdate(update: Readonly<SheetUpdate>): Record<string, unknown> | null {
    if (update.kind === "sortRange") {
        if (update.sortSpecs.length === 0) {
            throw validationError("invalid_input", "sortRange.sortSpecs cannot be empty");
        }
        return {
            sortRange: {
                range: gridRangeApi(update.range, "sortRange.range"),
                sortSpecs: sortSpecsApi(update.sortSpecs),
            },
        };
    }
    if (update.kind === "setBasicFilter") {
        return { setBasicFilter: { filter: basicFilterApi(update.filter) } };
    }
    if (update.kind === "clearBasicFilter") {
        return { clearBasicFilter: { sheetId: requireNonNegInt(update.sheetId, "clearBasicFilter.sheetId") } };
    }
    if (update.kind === "addFilterView") {
        const filter: Record<string, unknown> = {
            title: requireNonEmpty(update.title, "addFilterView.title"),
            range: gridRangeApi(update.range, "addFilterView.range"),
        };
        if (update.sortSpecs !== undefined && update.sortSpecs.length > 0) {
            filter["sortSpecs"] = sortSpecsApi(update.sortSpecs);
        }
        if (update.criteria !== undefined) {
            filter["criteria"] = filterCriteriaMapApi(update.criteria);
        }
        return { addFilterView: { filter: filter } };
    }
    if (update.kind === "deleteFilterView") {
        return { deleteFilterView: { filterId: requireNonNegInt(update.filterId, "deleteFilterView.filterId") } };
    }
    if (update.kind === "setDataValidation") {
        const payload: Record<string, unknown> = {
            range: gridRangeApi(update.range, "setDataValidation.range"),
        };
        if (update.rule !== null) {
            payload["rule"] = dataValidationRuleApi(update.rule);
        }
        return { setDataValidation: payload };
    }
    if (update.kind === "trimWhitespace") {
        return { trimWhitespace: { range: gridRangeApi(update.range, "trimWhitespace.range") } };
    }
    if (update.kind === "deleteDuplicates") {
        const payload: Record<string, unknown> = { range: gridRangeApi(update.range, "deleteDuplicates.range") };
        if (update.comparisonColumns !== undefined && update.comparisonColumns.length > 0) {
            const cols: Record<string, unknown>[] = [];
            for (const c of update.comparisonColumns) {
                if (c.dimension !== "COLUMNS") {
                    throw validationError("invalid_input", "deleteDuplicates.comparisonColumns[].dimension must be COLUMNS");
                }
                cols.push(dimensionRangeApi(c, "deleteDuplicates.comparisonColumns", true));
            }
            payload["comparisonColumns"] = cols;
        }
        return { deleteDuplicates: payload };
    }
    if (update.kind === "textToColumns") {
        const delimiter = update.delimiter;
        const delimiterType = update.delimiterType;
        if (delimiter !== undefined && delimiterType !== undefined && delimiterType !== "CUSTOM") {
            throw validationError("invalid_input", "textToColumns.delimiter is only valid when delimiterType is CUSTOM");
        }
        const effectiveType = delimiterType !== undefined ? delimiterType : (delimiter !== undefined ? "CUSTOM" : "AUTODETECT");
        const payload: Record<string, unknown> = {
            source: gridRangeApi(update.source, "textToColumns.source"),
            delimiterType: effectiveType,
        };
        if (effectiveType === "CUSTOM") {
            if (delimiter === undefined || delimiter.length === 0) {
                throw validationError("invalid_input", "textToColumns.delimiter is required when delimiterType is CUSTOM");
            }
            payload["delimiter"] = delimiter;
        }
        return { textToColumns: payload };
    }
    return null;
}

function encodeRuleAndChartUpdate(update: Readonly<SheetUpdate>): Record<string, unknown> | null {
    if (update.kind === "addNamedRange") {
        const nr: Record<string, unknown> = {
            name: requireNonEmpty(update.name, "addNamedRange.name"),
            range: gridRangeApi(update.range, "addNamedRange.range"),
        };
        if (update.namedRangeId !== undefined) {
            nr["namedRangeId"] = requireNonEmpty(update.namedRangeId, "addNamedRange.namedRangeId");
        }
        return { addNamedRange: { namedRange: nr } };
    }
    if (update.kind === "updateNamedRange") {
        const nr: Record<string, unknown> = {
            namedRangeId: requireNonEmpty(update.namedRangeId, "updateNamedRange.namedRangeId"),
        };
        const fields: string[] = [];
        if (update.name !== undefined) {
            nr["name"] = requireNonEmpty(update.name, "updateNamedRange.name");
            fields.push("name");
        }
        if (update.range !== undefined) {
            nr["range"] = gridRangeApi(update.range, "updateNamedRange.range");
            fields.push("range");
        }
        return {
            updateNamedRange: {
                namedRange: nr,
                fields: requireNonEmptyMask(fields, "updateNamedRange"),
            },
        };
    }
    if (update.kind === "deleteNamedRange") {
        return {
            deleteNamedRange: {
                namedRangeId: requireNonEmpty(update.namedRangeId, "deleteNamedRange.namedRangeId"),
            },
        };
    }
    if (update.kind === "addConditionalFormatRule") {
        return {
            addConditionalFormatRule: {
                rule: conditionalRuleApi(update.ranges, update.condition, update.format, "addConditionalFormatRule"),
                index: update.index !== undefined ? requireNonNegInt(update.index, "addConditionalFormatRule.index") : 0,
            },
        };
    }
    if (update.kind === "updateConditionalFormatRule") {
        const hasRule = update.rule !== undefined;
        const hasNewIndex = update.newIndex !== undefined;
        if (hasRule === hasNewIndex) {
            throw validationError("invalid_input", "updateConditionalFormatRule requires exactly one of rule or newIndex");
        }
        const sheetId = requireNonNegInt(update.sheetId, "updateConditionalFormatRule.sheetId");
        const payload: Record<string, unknown> = {
            index: requireNonNegInt(update.index, "updateConditionalFormatRule.index"),
        };
        if (update.rule !== undefined) {
            for (const r of update.rule.ranges) {
                if (r.sheetId !== sheetId) {
                    throw validationError(
                        "invalid_input",
                        "updateConditionalFormatRule.rule.ranges[].sheetId must match updateConditionalFormatRule.sheetId",
                    );
                }
            }
            payload["rule"] = conditionalRuleApi(
                update.rule.ranges,
                update.rule.condition,
                update.rule.format,
                "updateConditionalFormatRule.rule",
            );
        } else if (update.newIndex !== undefined) {
            // Google Sheets API v4 expects `sheetId` only for the `newIndex` move instruction.
            payload["sheetId"] = sheetId;
            payload["newIndex"] = requireNonNegInt(update.newIndex, "updateConditionalFormatRule.newIndex");
        }
        return { updateConditionalFormatRule: payload };
    }
    if (update.kind === "deleteConditionalFormatRule") {
        return {
            deleteConditionalFormatRule: {
                sheetId: requireNonNegInt(update.sheetId, "deleteConditionalFormatRule.sheetId"),
                index: requireNonNegInt(update.index, "deleteConditionalFormatRule.index"),
            },
        };
    }
    if (update.kind === "addProtectedRange") {
        const hasRange = update.range !== undefined;
        const hasNamed = update.namedRangeId !== undefined;
        if (hasRange === hasNamed) {
            throw validationError("invalid_input", "addProtectedRange requires exactly one of range or namedRangeId");
        }
        const pr: Record<string, unknown> = {};
        if (update.range !== undefined) pr["range"] = gridRangeApi(update.range, "addProtectedRange.range");
        if (update.namedRangeId !== undefined) pr["namedRangeId"] = requireNonEmpty(update.namedRangeId, "addProtectedRange.namedRangeId");
        if (update.description !== undefined) pr["description"] = update.description;
        if (update.warningOnly !== undefined) pr["warningOnly"] = update.warningOnly;
        const editors = editorsApi(update.editorUsers, update.editorGroups);
        if (editors !== null) pr["editors"] = editors;
        return { addProtectedRange: { protectedRange: pr } };
    }
    if (update.kind === "updateProtectedRange") {
        const pr: Record<string, unknown> = {
            protectedRangeId: requireNonNegInt(update.protectedRangeId, "updateProtectedRange.protectedRangeId"),
        };
        const fields: string[] = [];
        if (update.range !== undefined) { pr["range"] = gridRangeApi(update.range, "updateProtectedRange.range"); fields.push("range"); }
        if (update.description !== undefined) { pr["description"] = update.description; fields.push("description"); }
        if (update.warningOnly !== undefined) { pr["warningOnly"] = update.warningOnly; fields.push("warningOnly"); }
        const editors: Record<string, unknown> = {};
        if (update.editorUsers !== undefined) {
            editors["users"] = requireNonEmptyList(update.editorUsers, "updateProtectedRange.editorUsers");
            fields.push("editors.users");
        }
        if (update.editorGroups !== undefined) {
            editors["groups"] = requireNonEmptyList(update.editorGroups, "updateProtectedRange.editorGroups");
            fields.push("editors.groups");
        }
        if (Object.keys(editors).length > 0) pr["editors"] = editors;
        return {
            updateProtectedRange: {
                protectedRange: pr,
                fields: requireNonEmptyMask(fields, "updateProtectedRange"),
            },
        };
    }
    if (update.kind === "deleteProtectedRange") {
        return {
            deleteProtectedRange: {
                protectedRangeId: requireNonNegInt(update.protectedRangeId, "deleteProtectedRange.protectedRangeId"),
            },
        };
    }
    if (update.kind === "addChart") {
        return {
            addChart: {
                chart: {
                    spec: basicChartSpecApi(update.spec),
                    position: chartPositionApi(update.position),
                },
            },
        };
    }
    if (update.kind === "updateChartSpec") {
        return {
            updateChartSpec: {
                chartId: requireNonNegInt(update.chartId, "updateChartSpec.chartId"),
                spec: basicChartSpecApi(update.spec),
            },
        };
    }
    if (update.kind === "deleteEmbeddedObject") {
        return {
            deleteEmbeddedObject: {
                objectId: requireNonNegInt(update.objectId, "deleteEmbeddedObject.objectId"),
            },
        };
    }
    return null;
}

function encodeCommentUpdate(update: Readonly<SheetUpdate>): Record<string, unknown> | null {
    if (update.kind === "insertComment") {
        return encodeInsertComment(update);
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
    return null;
}

// Individual comment encoders are exported for top-level comment helpers in `lib.ts` so they
// bypass the full `encodeUpdate` dispatcher and stay within the compiler's authority-analysis limit.
export function encodeInsertComment(
    update: { readonly coordinate: Readonly<GridCoordinate>; readonly content: string; readonly assigneeEmailAddress?: string },
): Record<string, unknown> {
    const payload: Record<string, unknown> = {
        coordinate: gridCoordinateApi(update.coordinate, "insertComment.coordinate"),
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
    return {
        updateCommentPost: {
            commentId: requireNonEmpty(update.commentId, "updateCommentPost.commentId"),
            postId: requireNonEmpty(update.postId, "updateCommentPost.postId"),
            content: requireBoundedText(update.content, "updateCommentPost.content"),
        },
    };
}

export function encodeDeleteComment(update: Readonly<DeleteCommentUpdate>): Record<string, unknown> {
    return {
        deleteComment: {
            commentId: requireNonEmpty(update.commentId, "deleteComment.commentId"),
        },
    };
}

export function encodeDeleteCommentReply(update: Readonly<DeleteCommentReplyUpdate>): Record<string, unknown> {
    return {
        deleteCommentReply: {
            commentId: requireNonEmpty(update.commentId, "deleteCommentReply.commentId"),
            postId: requireNonEmpty(update.postId, "deleteCommentReply.postId"),
        },
    };
}

export function encodeAddCommentReply(update: Readonly<AddCommentReplyUpdate>): Record<string, unknown> {
    const commentId = requireNonEmpty(update.commentId, "addCommentReply.commentId");
    const post: Record<string, unknown> = {};
    let action: CommentAction | undefined;
    if (update.commentAction !== undefined) {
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
        if (action !== undefined) {
            throw validationError("invalid_input", "addCommentReply.assigneeEmail cannot be combined with commentAction");
        }
        post["assigneeEmail"] = requireBoundedText(update.assigneeEmail, "addCommentReply.assigneeEmail");
    }
    return {
        addCommentReply: {
            commentId: commentId,
            post: post,
        },
    };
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
    for (let i = 0; i < value.length; i += 1) {
        const code = value.charCodeAt(i);
        if (code <= 0x7f) {
            bytes += 1;
        } else if (code <= 0x7ff) {
            bytes += 2;
        } else if (code >= 0xd800 && code <= 0xdbff && i + 1 < value.length) {
            const next = value.charCodeAt(i + 1);
            if (next >= 0xdc00 && next <= 0xdfff) {
                bytes += 4;
                i += 1;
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
// Patch & cell encoders (automatic `fields` mask computation)
// ---------------------------------------------------------------------------

function encodeSpreadsheetPropertiesPatch(patch: SpreadsheetPropertiesPatch): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    if (patch.title !== undefined) {
        body["title"] = requireNonEmpty(patch.title, "properties.title");
        fields.push("title");
    }
    if (patch.locale !== undefined) {
        body["locale"] = requireNonEmpty(patch.locale, "properties.locale").trim();
        fields.push("locale");
    }
    if (patch.autoRecalc !== undefined) {
        body["autoRecalc"] = patch.autoRecalc;
        fields.push("autoRecalc");
    }
    if (patch.timeZone !== undefined) {
        body["timeZone"] = requireNonEmpty(patch.timeZone, "properties.timeZone").trim();
        fields.push("timeZone");
    }
    return { body: body, fields: fields };
}

function encodeSheetPropertiesPatch(sheetId: number, patch: SheetPropertiesPatch): EncodedPatch {
    const body: Record<string, unknown> = { sheetId: sheetId };
    const fields: string[] = [];
    if (patch.title !== undefined) {
        body["title"] = requireNonEmpty(patch.title, "properties.title");
        fields.push("title");
    }
    if (patch.index !== undefined) {
        body["index"] = requireNonNegInt(patch.index, "properties.index");
        fields.push("index");
    }
    if (patch.hidden !== undefined) { body["hidden"] = patch.hidden; fields.push("hidden"); }
    if (patch.tabColor !== undefined) {
        fields.push("tabColorStyle");
        if (patch.tabColor !== null) body["tabColorStyle"] = colorStyleApi(patch.tabColor, "properties.tabColor");
    }
    if (patch.rightToLeft !== undefined) { body["rightToLeft"] = patch.rightToLeft; fields.push("rightToLeft"); }

    const gp: Record<string, unknown> = {};
    if (patch.rowCount !== undefined) { gp["rowCount"] = requirePosInt(patch.rowCount, "properties.rowCount"); fields.push("gridProperties.rowCount"); }
    if (patch.columnCount !== undefined) { gp["columnCount"] = requirePosInt(patch.columnCount, "properties.columnCount"); fields.push("gridProperties.columnCount"); }
    if (patch.frozenRowCount !== undefined) { gp["frozenRowCount"] = requireNonNegInt(patch.frozenRowCount, "properties.frozenRowCount"); fields.push("gridProperties.frozenRowCount"); }
    if (patch.frozenColumnCount !== undefined) { gp["frozenColumnCount"] = requireNonNegInt(patch.frozenColumnCount, "properties.frozenColumnCount"); fields.push("gridProperties.frozenColumnCount"); }
    if (patch.hideGridlines !== undefined) { gp["hideGridlines"] = patch.hideGridlines; fields.push("gridProperties.hideGridlines"); }
    if (Object.keys(gp).length > 0) body["gridProperties"] = gp;

    return { body: body, fields: fields };
}

function encodeDimensionPropertiesPatch(patch: DimensionPropertiesPatch): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    if (patch.pixelSize !== undefined) {
        body["pixelSize"] = requirePosInt(patch.pixelSize, "properties.pixelSize");
        fields.push("pixelSize");
    }
    if (patch.hiddenByUser !== undefined) {
        body["hiddenByUser"] = patch.hiddenByUser;
        fields.push("hiddenByUser");
    }
    return { body: body, fields: fields };
}

function encodeCellRows(
    rows: readonly (readonly Readonly<CellInput>[])[],
    label: string,
    requireUniformMask: boolean,
): { rows: Record<string, unknown>[]; fields: string[] } {
    if (rows.length === 0) {
        throw validationError("invalid_input", label + " cannot be empty");
    }
    const outRows: Record<string, unknown>[] = [];
    const fieldSet = new Set<string>();
    const fields: string[] = [];
    let totalCells = 0;
    let expectedMask: string | undefined = undefined;

    for (const row of rows) {
        const values: Record<string, unknown>[] = [];
        for (const cell of row) {
            totalCells += 1;
            const encoded = encodeCellInput(cell, label);
            if (requireUniformMask) {
                if (encoded.fields.length === 0) {
                    throw validationError(
                        "empty_patch",
                        label + " cells cannot be empty objects (use { value: null } to clear a value, or split into separate updateCells updates)",
                    );
                }
                const canonical = encoded.fields.slice().sort().join(",");
                if (expectedMask === undefined) {
                    expectedMask = canonical;
                } else if (canonical !== expectedMask) {
                    throw validationError(
                        "invalid_input",
                        label + " cells must share the same field mask so untouched fields on sibling cells are not cleared; split heterogeneous edits into separate updateCells entries",
                    );
                }
            }
            values.push(encoded.body);
            for (const f of encoded.fields) {
                if (!fieldSet.has(f)) {
                    fieldSet.add(f);
                    fields.push(f);
                }
            }
        }
        outRows.push({ values: values });
    }
    if (totalCells === 0) {
        throw validationError("invalid_input", label + " must contain at least one cell");
    }
    return { rows: outRows, fields: fields };
}

function encodeCellInput(cell: Readonly<CellInput>, label: string): EncodedPatch {
    if (cell.value !== undefined && cell.formula !== undefined) {
        throw validationError("invalid_input", label + " cannot specify both value and formula");
    }
    const body: Record<string, unknown> = {};
    const fields: string[] = [];

    if (cell.formula !== undefined) {
        body["userEnteredValue"] = { formulaValue: requireNonEmpty(cell.formula, label + ".formula") };
        fields.push("userEnteredValue");
    } else if (cell.value !== undefined) {
        fields.push("userEnteredValue");
        if (cell.value !== null) {
            body["userEnteredValue"] = extendedValueApi(cell.value, label + ".value");
        }
    }

    if (cell.format !== undefined) {
        const fmt = encodeCellFormatPatch(cell.format, false);
        if (fmt.fields.length === 0) {
            throw validationError("empty_patch", label + ".format must set at least one property");
        }
        body["userEnteredFormat"] = fmt.body;
        for (const f of fmt.fields) {
            fields.push("userEnteredFormat." + f);
        }
    }

    if (cell.note !== undefined) {
        fields.push("note");
        if (cell.note !== null) body["note"] = cell.note;
    }

    if (cell.dataValidation !== undefined) {
        fields.push("dataValidation");
        if (cell.dataValidation !== null) body["dataValidation"] = dataValidationRuleApi(cell.dataValidation);
    }

    return { body: body, fields: fields };
}

function encodeCellFormatPatch(patch: CellFormatPatch, rejectNulls: boolean): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    const numberFormat = patch.numberFormat;
    if (numberFormat !== undefined) {
        fields.push("numberFormat");
        if (numberFormat !== null) {
            const nf: Record<string, unknown> = { type: numberFormat.type };
            if (numberFormat.pattern !== undefined) nf["pattern"] = numberFormat.pattern;
            body["numberFormat"] = nf;
        } else if (rejectNulls) {
            throw validationError("invalid_input", "Conditional format rules cannot clear numberFormat with null");
        }
    }
    const backgroundColor = patch.backgroundColor;
    if (backgroundColor !== undefined) {
        fields.push("backgroundColorStyle");
        if (backgroundColor !== null) {
            body["backgroundColorStyle"] = colorStyleApi(backgroundColor, "format.backgroundColor");
        } else if (rejectNulls) {
            throw validationError("invalid_input", "Conditional format rules cannot clear backgroundColor with null");
        }
    }
    const borders = patch.borders;
    if (borders !== undefined) {
        if (borders === null) {
            if (rejectNulls) throw validationError("invalid_input", "Conditional format rules cannot clear borders with null");
            fields.push("borders");
        } else {
            const b = bordersApi(borders);
            if (Object.keys(b).length === 0) {
                throw validationError("empty_patch", "format.borders must set at least one side or null");
            }
            body["borders"] = b;
            for (const side of Object.keys(b)) {
                fields.push("borders." + side);
            }
        }
    }
    const padding = patch.padding;
    if (padding !== undefined) {
        if (padding === null) {
            if (rejectNulls) throw validationError("invalid_input", "Conditional format rules cannot clear padding with null");
            fields.push("padding");
        } else {
            const p = paddingApi(padding);
            if (Object.keys(p).length === 0) {
                throw validationError("empty_patch", "format.padding must set at least one side or null");
            }
            body["padding"] = p;
            for (const side of Object.keys(p)) {
                fields.push("padding." + side);
            }
        }
    }
    const horizontalAlignment = patch.horizontalAlignment;
    if (horizontalAlignment !== undefined) {
        fields.push("horizontalAlignment");
        if (horizontalAlignment !== null) {
            body["horizontalAlignment"] = horizontalAlignment;
        } else if (rejectNulls) {
            throw validationError("invalid_input", "Conditional format rules cannot clear horizontalAlignment with null");
        }
    }
    const verticalAlignment = patch.verticalAlignment;
    if (verticalAlignment !== undefined) {
        fields.push("verticalAlignment");
        if (verticalAlignment !== null) {
            body["verticalAlignment"] = verticalAlignment;
        } else if (rejectNulls) {
            throw validationError("invalid_input", "Conditional format rules cannot clear verticalAlignment with null");
        }
    }
    const wrapStrategy = patch.wrapStrategy;
    if (wrapStrategy !== undefined) {
        fields.push("wrapStrategy");
        if (wrapStrategy !== null) {
            body["wrapStrategy"] = wrapStrategy;
        } else if (rejectNulls) {
            throw validationError("invalid_input", "Conditional format rules cannot clear wrapStrategy with null");
        }
    }
    const textFormat = patch.textFormat;
    if (textFormat !== undefined) {
        const tf = encodeTextFormatPatch(textFormat, rejectNulls);
        if (tf.fields.length === 0) {
            throw validationError("empty_patch", "format.textFormat must set at least one property");
        }
        body["textFormat"] = tf.body;
        for (const f of tf.fields) {
            fields.push("textFormat." + f);
        }
    }
    return { body: body, fields: fields };
}

function encodeTextFormatPatch(patch: TextFormatPatch, rejectNulls: boolean): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    const foregroundColor = patch.foregroundColor;
    if (foregroundColor !== undefined) {
        fields.push("foregroundColorStyle");
        if (foregroundColor !== null) {
            body["foregroundColorStyle"] = colorStyleApi(foregroundColor, "textFormat.foregroundColor");
        } else if (rejectNulls) {
            throw validationError("invalid_input", "Conditional format rules cannot clear foregroundColor with null");
        }
    }
    const fontFamily = patch.fontFamily;
    if (fontFamily !== undefined) {
        fields.push("fontFamily");
        if (fontFamily !== null) {
            body["fontFamily"] = requireNonEmpty(fontFamily, "textFormat.fontFamily");
        } else if (rejectNulls) {
            throw validationError("invalid_input", "Conditional format rules cannot clear fontFamily with null");
        }
    }
    const fontSize = patch.fontSize;
    if (fontSize !== undefined) {
        fields.push("fontSize");
        if (fontSize !== null) {
            body["fontSize"] = requirePosInt(fontSize, "textFormat.fontSize");
        } else if (rejectNulls) {
            throw validationError("invalid_input", "Conditional format rules cannot clear fontSize with null");
        }
    }
    if (patch.bold !== undefined) { body["bold"] = patch.bold; fields.push("bold"); }
    if (patch.italic !== undefined) { body["italic"] = patch.italic; fields.push("italic"); }
    if (patch.strikethrough !== undefined) { body["strikethrough"] = patch.strikethrough; fields.push("strikethrough"); }
    if (patch.underline !== undefined) { body["underline"] = patch.underline; fields.push("underline"); }
    const linkUri = patch.linkUri;
    if (linkUri !== undefined) {
        fields.push("link");
        if (linkUri !== null) {
            body["link"] = { uri: requireNonEmpty(linkUri, "textFormat.linkUri") };
        } else if (rejectNulls) {
            throw validationError("invalid_input", "Conditional format rules cannot clear linkUri with null");
        }
    }
    return { body: body, fields: fields };
}

// ---------------------------------------------------------------------------
// Primitive encoders & validation helpers (ordered below their callers)
// ---------------------------------------------------------------------------

// Accept strictly `/spreadsheets/d/<id>(/...)` (rejecting `/spreadsheets/d/e/...` published URLs)
// or `/spreadsheets/u/<digits>/d/<id>(/...)`.
function extractSheetsPathId(path: string): string | null {
    const parts = path.split("/");
    let idIndex = -1;
    if (parts.length >= 4 && parts[1] === "spreadsheets" && parts[2] === "d") {
        idIndex = 3;
    } else if (
        parts.length >= 6
        && parts[1] === "spreadsheets"
        && parts[2] === "u"
        && DIGITS_PATTERN.test(parts[3])
        && parts[4] === "d"
    ) {
        idIndex = 5;
    }
    if (idIndex < 0) return null;
    const candidate = parts[idIndex];
    if (candidate === "e" && parts.length > idIndex + 1) {
        return null;
    }
    return SPREADSHEET_ID_PATTERN.test(candidate) ? candidate : null;
}

function parseUrlOrThrow(raw: string, code: string, message: string): ReturnType<typeof parse> {
    try {
        return parse(raw);
    } catch (_err) {
        throw validationError(code, message);
    }
}

function extendedValueApi(value: string | number | boolean, label: string): Record<string, unknown> {
    if (typeof value === "string") return { stringValue: value };
    if (typeof value === "boolean") return { boolValue: value };
    if (!Number.isFinite(value)) {
        throw validationError("invalid_input", label + " must be a finite number");
    }
    return { numberValue: value };
}

function gridCoordinateApi(coord: Readonly<GridCoordinate>, label: string): Record<string, unknown> {
    return {
        sheetId: requireNonNegInt(coord.sheetId, label + ".sheetId"),
        rowIndex: requireNonNegInt(coord.rowIndex, label + ".rowIndex"),
        columnIndex: requireNonNegInt(coord.columnIndex, label + ".columnIndex"),
    };
}

function gridRangeApi(range: Readonly<GridRange>, label: string): Record<string, unknown> {
    const out: Record<string, unknown> = {
        sheetId: requireNonNegInt(range.sheetId, label + ".sheetId"),
    };
    const startRow = range.startRowIndex !== undefined ? requireRangeNonNegInt(range.startRowIndex, label + ".startRowIndex") : undefined;
    const endRow = range.endRowIndex !== undefined ? requireRangePosInt(range.endRowIndex, label + ".endRowIndex") : undefined;
    const startCol = range.startColumnIndex !== undefined ? requireRangeNonNegInt(range.startColumnIndex, label + ".startColumnIndex") : undefined;
    const endCol = range.endColumnIndex !== undefined ? requireRangePosInt(range.endColumnIndex, label + ".endColumnIndex") : undefined;
    if (startRow !== undefined && endRow !== undefined && endRow <= startRow) {
        throw validationError("invalid_range", label + ".endRowIndex must be greater than startRowIndex");
    }
    if (startCol !== undefined && endCol !== undefined && endCol <= startCol) {
        throw validationError("invalid_range", label + ".endColumnIndex must be greater than startColumnIndex");
    }
    if (startRow !== undefined) out["startRowIndex"] = startRow;
    if (endRow !== undefined) out["endRowIndex"] = endRow;
    if (startCol !== undefined) out["startColumnIndex"] = startCol;
    if (endCol !== undefined) out["endColumnIndex"] = endCol;
    return out;
}

function dimensionRangeApi(range: Readonly<DimensionRange>, label: string, requireBounds: boolean): Record<string, unknown> {
    const out: Record<string, unknown> = {
        sheetId: requireNonNegInt(range.sheetId, label + ".sheetId"),
        dimension: validateDimension(range.dimension),
    };
    const start = range.startIndex !== undefined ? requireRangeNonNegInt(range.startIndex, label + ".startIndex") : undefined;
    const end = range.endIndex !== undefined ? requireRangePosInt(range.endIndex, label + ".endIndex") : undefined;
    if (requireBounds && (start === undefined || end === undefined)) {
        throw validationError("invalid_range", label + " requires both startIndex and endIndex");
    }
    if (start !== undefined && end !== undefined && end <= start) {
        throw validationError("invalid_range", label + ".endIndex must be greater than startIndex");
    }
    if (start !== undefined) out["startIndex"] = start;
    if (end !== undefined) out["endIndex"] = end;
    return out;
}

function borderApi(border: Border, label: string): Record<string, unknown> {
    const out: Record<string, unknown> = { style: border.style };
    if (border.color !== undefined) out["colorStyle"] = colorStyleApi(border.color, label + ".color");
    return out;
}

function bordersApi(borders: Borders): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    if (borders.top !== undefined) out["top"] = borderApi(borders.top, "borders.top");
    if (borders.bottom !== undefined) out["bottom"] = borderApi(borders.bottom, "borders.bottom");
    if (borders.left !== undefined) out["left"] = borderApi(borders.left, "borders.left");
    if (borders.right !== undefined) out["right"] = borderApi(borders.right, "borders.right");
    return out;
}

function paddingApi(pad: Padding): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    if (pad.top !== undefined) out["top"] = requireNonNegInt(pad.top, "padding.top");
    if (pad.right !== undefined) out["right"] = requireNonNegInt(pad.right, "padding.right");
    if (pad.bottom !== undefined) out["bottom"] = requireNonNegInt(pad.bottom, "padding.bottom");
    if (pad.left !== undefined) out["left"] = requireNonNegInt(pad.left, "padding.left");
    return out;
}

function dataValidationRuleApi(rule: DataValidationRule): Record<string, unknown> {
    const out: Record<string, unknown> = { condition: booleanConditionApi(rule.condition) };
    if (rule.inputMessage !== undefined) out["inputMessage"] = rule.inputMessage;
    if (rule.strict !== undefined) out["strict"] = rule.strict;
    if (rule.showCustomUi !== undefined) out["showCustomUi"] = rule.showCustomUi;
    return out;
}

function sortSpecsApi(specs: readonly Readonly<SortSpec>[]): Record<string, unknown>[] {
    const out: Record<string, unknown>[] = [];
    for (const s of specs) {
        const item: Record<string, unknown> = {
            dimensionIndex: requireNonNegInt(s.dimensionIndex, "sortSpecs[].dimensionIndex"),
            sortOrder: s.sortOrder ?? "ASCENDING",
        };
        out.push(item);
    }
    return out;
}

function filterCriteriaMapApi(criteria: Record<string, FilterCriteria>): Record<string, unknown> {
    const out: Record<string, unknown> = {};
    for (const key of Object.keys(criteria)) {
        if (!DIGITS_PATTERN.test(key)) {
            throw validationError("invalid_input", "filter criteria keys must be non-negative column indices, got " + JSON.stringify(key));
        }
        const entry = criteria[key];
        const wire: Record<string, unknown> = {};
        if (entry.hiddenValues !== undefined) wire["hiddenValues"] = entry.hiddenValues;
        if (entry.condition !== undefined) wire["condition"] = booleanConditionApi(entry.condition);
        out[key] = wire;
    }
    return out;
}

function basicFilterApi(filter: BasicFilter): Record<string, unknown> {
    const out: Record<string, unknown> = { range: gridRangeApi(filter.range, "filter.range") };
    if (filter.sortSpecs !== undefined && filter.sortSpecs.length > 0) out["sortSpecs"] = sortSpecsApi(filter.sortSpecs);
    if (filter.criteria !== undefined) out["criteria"] = filterCriteriaMapApi(filter.criteria);
    return out;
}

function conditionalRuleApi(
    ranges: readonly Readonly<GridRange>[],
    condition: BooleanCondition,
    format: CellFormatPatch,
    label: string,
): Record<string, unknown> {
    if (ranges.length === 0) {
        throw validationError("invalid_input", label + ".ranges cannot be empty");
    }
    const encodedRanges: Record<string, unknown>[] = [];
    for (const r of ranges) encodedRanges.push(gridRangeApi(r, label + ".ranges"));
    const encodedFmt = encodeCellFormatPatch(format, true);
    if (encodedFmt.fields.length === 0) {
        throw validationError("empty_patch", label + ".format must set at least one property");
    }
    return {
        ranges: encodedRanges,
        booleanRule: {
            condition: booleanConditionApi(condition),
            format: encodedFmt.body,
        },
    };
}

function booleanConditionApi(cond: BooleanCondition): Record<string, unknown> {
    const out: Record<string, unknown> = { type: cond.type };
    if (cond.values !== undefined && cond.values.length > 0) {
        const vals: Record<string, unknown>[] = [];
        for (const v of cond.values) {
            const hasVal = v.userEnteredValue !== undefined;
            const hasRel = v.relativeDate !== undefined;
            if (hasVal === hasRel) {
                throw validationError("invalid_input", "ConditionValue requires exactly one of userEnteredValue or relativeDate");
            }
            const item: Record<string, unknown> = {};
            if (v.userEnteredValue !== undefined) item["userEnteredValue"] = v.userEnteredValue;
            if (v.relativeDate !== undefined) item["relativeDate"] = v.relativeDate;
            vals.push(item);
        }
        out["values"] = vals;
    }
    return out;
}

function editorsApi(users: readonly string[] | undefined, groups: readonly string[] | undefined): Record<string, unknown> | null {
    const out: Record<string, unknown> = {};
    if (users !== undefined && users.length > 0) out["users"] = requireNonEmptyList(users, "editorUsers");
    if (groups !== undefined && groups.length > 0) out["groups"] = requireNonEmptyList(groups, "editorGroups");
    return Object.keys(out).length > 0 ? out : null;
}

function requireNonEmptyList(list: readonly string[], label: string): string[] {
    const out: string[] = [];
    for (const item of list) {
        out.push(requireNonEmpty(item, label));
    }
    return out;
}

function basicChartSpecApi(spec: BasicChartSpecInput): Record<string, unknown> {
    if (spec.seriesRanges.length === 0) {
        throw validationError("invalid_input", "chart spec.seriesRanges cannot be empty");
    }
    const series: Record<string, unknown>[] = [];
    for (const sr of spec.seriesRanges) {
        series.push({ series: { sourceRange: { sources: [gridRangeApi(sr, "spec.seriesRanges")] } } });
    }
    const basicChart: Record<string, unknown> = {
        chartType: spec.chartType,
        legendPosition: spec.legendPosition ?? "BOTTOM_LEGEND",
        domains: [{ domain: { sourceRange: { sources: [gridRangeApi(spec.domainRange, "spec.domainRange")] } } }],
        series: series,
        headerCount: spec.headerCount !== undefined ? requireNonNegInt(spec.headerCount, "spec.headerCount") : 1,
    };
    if (spec.stackedType !== undefined) basicChart["stackedType"] = spec.stackedType;
    const out: Record<string, unknown> = { basicChart: basicChart };
    if (spec.title !== undefined) out["title"] = spec.title;
    if (spec.subtitle !== undefined) out["subtitle"] = spec.subtitle;
    return out;
}

function chartPositionApi(pos: ChartPositionInput): Record<string, unknown> {
    const overlay: Record<string, unknown> = {
        anchorCell: {
            sheetId: requireNonNegInt(pos.sheetId, "position.sheetId"),
            rowIndex: pos.rowIndex !== undefined ? requireNonNegInt(pos.rowIndex, "position.rowIndex") : 0,
            columnIndex: pos.columnIndex !== undefined ? requireNonNegInt(pos.columnIndex, "position.columnIndex") : 0,
        },
    };
    if (pos.offsetXPixels !== undefined) overlay["offsetXPixels"] = requireNonNegInt(pos.offsetXPixels, "position.offsetXPixels");
    if (pos.offsetYPixels !== undefined) overlay["offsetYPixels"] = requireNonNegInt(pos.offsetYPixels, "position.offsetYPixels");
    if (pos.widthPixels !== undefined) overlay["widthPixels"] = requirePosInt(pos.widthPixels, "position.widthPixels");
    if (pos.heightPixels !== undefined) overlay["heightPixels"] = requirePosInt(pos.heightPixels, "position.heightPixels");
    return { overlayPosition: overlay };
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

function requireRangeNonNegInt(value: number, label: string): number {
    if (!Number.isSafeInteger(value) || value < 0) {
        throw validationError("invalid_range", label + " must be a non-negative integer, got " + value.toString());
    }
    return value;
}

function requireRangePosInt(value: number, label: string): number {
    if (!Number.isSafeInteger(value) || value < 1) {
        throw validationError("invalid_range", label + " must be a positive integer, got " + value.toString());
    }
    return value;
}

function requireNonEmptyMask(fields: string[], label: string): string {
    if (fields.length === 0) {
        throw validationError("empty_patch", label + " must specify at least one property to update");
    }
    return fields.join(",");
}

function colorStyleApi(input: ColorHex, label: string): Record<string, unknown> {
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
    return { rgbColor: { red: red, green: green, blue: blue } };
}
