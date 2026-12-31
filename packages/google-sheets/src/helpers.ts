import { validationError } from "./errors";
import {
    CellMatch,
    CellValue,
    CommentAnchor,
    CommentLocation,
    CommentThread,
    FindCellsOptions,
    GridRange,
    ParsedA1Range,
    Sheet,
    Spreadsheet,
    ToMarkdownOptions,
    ToRecordsOptions,
} from "./types";

const SIMPLE_SHEET_NAME = /^[A-Za-z_][A-Za-z0-9_]*$/;
const BOOLEAN_KEYWORD = /^(?:true|false)$/i;
// `$` is only valid immediately before column letters or row digits (rejects `A$`, `$A$`, `$$1`).
const CELL_PART_PATTERN = /^(?:\$?([A-Za-z]+))?(?:\$?(\d+))?$/;
// Google Sheets supports up to 18,278 columns (`ZZZ`, 3 ASCII letters).
const MAX_A1_COLUMN_LETTERS = 3;

// ---------------------------------------------------------------------------
// Public pure in-memory helpers (helpers follow below their callers)
// ---------------------------------------------------------------------------

/**
 * Look up a worksheet tab by exact title or numeric `sheetId`.
 * @param spreadsheet Parsed `Spreadsheet` returned by `getSpreadsheet` or `createSpreadsheet`.
 * @param titleOrId Exact tab title or numeric `sheetId`.
 * @returns The matching `Sheet`, or `null` when not found.
 */
export function getSheet(spreadsheet: Readonly<Spreadsheet>, titleOrId: string | number): Sheet | null {
    for (const sheet of spreadsheet.sheets) {
        if (typeof titleOrId === "number") {
            if (sheet.properties.sheetId === titleOrId) return sheet;
        } else if (sheet.properties.title === titleOrId) {
            return sheet;
        }
    }
    return null;
}

/**
 * Resolve the anchored sheet, `GridRange`, and formatted A1 address for a
 * spreadsheet comment thread (or raw `anchorId`) fetched with `includeComments: true`.
 * Anchored threads returned by `getSpreadsheet(..., { includeComments: true })`
 * also carry this value directly on `comment.location`.
 * @param spreadsheet Spreadsheet returned by `getSpreadsheet(..., { includeComments: true })`.
 * @param anchorIdOrComment Either a `CommentThread` or its `anchorId` string.
 * @returns The resolved `CommentLocation`, or `null` when unanchored or not found.
 */
export function getCommentLocation(
    spreadsheet: Readonly<Spreadsheet>,
    anchorIdOrComment: string | Readonly<CommentThread>,
): CommentLocation | null {
    const anchorId = typeof anchorIdOrComment === "string" ? anchorIdOrComment : anchorIdOrComment.anchorId;
    if (anchorId.length === 0) return null;
    for (const sheet of spreadsheet.sheets) {
        for (const anchor of sheet.commentAnchors) {
            if (anchor.anchorId === anchorId) {
                return buildCommentLocation(sheet, anchor);
            }
        }
    }
    return null;
}

// Package-internal helper shared with `parseSpreadsheet` (not re-exported from `lib.ts`).
// Indexes sheet comment anchors once per spreadsheet parse (`O(anchors + comments)`).
export function populateCommentLocations(sheets: Sheet[], comments: CommentThread[]): void {
    if (comments.length === 0) return;
    const byAnchorId = new Map<string, { sheet: Sheet; anchor: CommentAnchor }>();
    for (const sheet of sheets) {
        for (const anchor of sheet.commentAnchors) {
            if (anchor.anchorId.length > 0 && !byAnchorId.has(anchor.anchorId)) {
                byAnchorId.set(anchor.anchorId, { sheet: sheet, anchor: anchor });
            }
        }
    }
    for (const comment of comments) {
        if (comment.anchorId.length === 0) continue;
        const entry = byAnchorId.get(comment.anchorId);
        if (entry !== undefined) {
            comment.location = buildCommentLocation(entry.sheet, entry.anchor);
        }
    }
}

/**
 * Convert a zero-based column index (`0` -> `"A"`, `25` -> `"Z"`, `26` -> `"AA"`) to A1 column letters.
 * @param index Zero-based column index (must be a non-negative safe integer).
 * @returns Uppercase A1 column label.
 */
export function columnToLetter(index: number): string {
    if (!Number.isSafeInteger(index) || index < 0 || index >= Number.MAX_SAFE_INTEGER) {
        throw validationError("invalid_input", "column index must be a non-negative integer less than MAX_SAFE_INTEGER");
    }
    let n = index + 1;
    let out = "";
    while (n > 0) {
        const rem = (n - 1) % 26;
        out = String.fromCharCode(65 + rem) + out;
        n = Math.floor((n - 1) / 26);
    }
    return out;
}

/**
 * Convert A1 column letters (`"A"` -> `0`, `"Z"` -> `25`, `"AA"` -> `26`) to a zero-based column index.
 * @param letters Case-insensitive ASCII letters (`A`–`Z`).
 * @returns Zero-based column index.
 */
export function letterToColumn(letters: string): number {
    const clean = letters.trim().toUpperCase();
    if (clean.length === 0) {
        throw validationError("invalid_input", "column letters cannot be empty");
    }
    let col = 0;
    for (let i = 0; i < clean.length; i += 1) {
        const code = clean.charCodeAt(i);
        if (code < 65 || code > 90) {
            throw validationError("invalid_input", "Invalid column letters: " + JSON.stringify(letters));
        }
        const digit = code - 64;
        if (col > Math.floor((Number.MAX_SAFE_INTEGER - digit) / 26)) {
            throw validationError("invalid_input", "Column label exceeds safe integer range: " + JSON.stringify(letters));
        }
        col = col * 26 + digit;
    }
    return col - 1;
}

/**
 * Parse an A1 notation range (e.g. `"A1"`, `"B2:D10"`, `"'Q1 Sales'!A:C"`, `"Sheet1!1:5"`, `"Summary"`)
 * into zero-based, half-open coordinates matching `GridRange`.
 * @param a1 A1 notation range string.
 * @returns Parsed sheet name and zero-based half-open row/column bounds.
 */
export function parseA1(a1: string): ParsedA1Range {
    const trimmed = a1.trim();
    if (trimmed.length === 0) {
        throw validationError("invalid_range", "A1 range cannot be empty");
    }
    const split = splitSheetPrefix(trimmed, a1);
    const sheetName = split.sheetName;
    const refPart = split.refPart;

    if (refPart === undefined) {
        return { sheetName: sheetName };
    }
    if (refPart.length === 0) {
        throw validationError("invalid_range", "Range reference after '!' cannot be empty");
    }

    const colon = refPart.indexOf(":");
    const startToken = colon >= 0 ? refPart.slice(0, colon) : refPart;
    const endToken = colon >= 0 ? refPart.slice(colon + 1) : undefined;
    if (endToken !== undefined && endToken.indexOf(":") >= 0) {
        throw validationError("invalid_range", "Invalid A1 range (multiple ':'): " + JSON.stringify(a1));
    }

    if (endToken === undefined) {
        // Without `:` or `!`, distinguish a single cell address (`A1`, `$B$3`) from an unquoted
        // sheet-only reference (`Summary`, `Sheet1`, `Sales_2025`).
        const maybeCell = tryParseCellToken(startToken);
        if (maybeCell !== null && maybeCell.col !== undefined && maybeCell.row !== undefined) {
            const out: ParsedA1Range = {
                startRowIndex: maybeCell.row,
                endRowIndex: maybeCell.row + 1,
                startColumnIndex: maybeCell.col,
                endColumnIndex: maybeCell.col + 1,
            };
            if (sheetName !== undefined) out.sheetName = sheetName;
            return out;
        }
        if (sheetName === undefined && isUnquotedSheetName(refPart)) {
            return { sheetName: refPart };
        }
        throw validationError("invalid_range", "Invalid A1 cell or sheet reference: " + JSON.stringify(a1));
    }

    const start = parseCellToken(startToken, a1);
    const end = parseCellToken(endToken, a1);
    const startOnlyCol = start.col !== undefined && start.row === undefined;
    const startOnlyRow = start.row !== undefined && start.col === undefined;
    const endOnlyCol = end.col !== undefined && end.row === undefined;
    const endOnlyRow = end.row !== undefined && end.col === undefined;
    if ((startOnlyCol && endOnlyRow) || (startOnlyRow && endOnlyCol)) {
        throw validationError("invalid_range", "Incompatible column-only and row-only endpoints in A1 range: " + JSON.stringify(a1));
    }

    const out: ParsedA1Range = {};
    if (sheetName !== undefined) out.sheetName = sheetName;

    if (start.col !== undefined && end.col !== undefined) {
        if (end.col < start.col) {
            throw validationError("invalid_range", "End column precedes start column in A1 range: " + JSON.stringify(a1));
        }
        out.startColumnIndex = start.col;
        out.endColumnIndex = end.col + 1;
    } else if (start.col !== undefined) {
        out.startColumnIndex = start.col;
    } else if (end.col !== undefined) {
        out.startColumnIndex = 0;
        out.endColumnIndex = end.col + 1;
    }

    if (start.row !== undefined && end.row !== undefined) {
        if (end.row < start.row) {
            throw validationError("invalid_range", "End row precedes start row in A1 range: " + JSON.stringify(a1));
        }
        out.startRowIndex = start.row;
        out.endRowIndex = end.row + 1;
    } else if (start.row !== undefined) {
        out.startRowIndex = start.row;
    } else if (end.row !== undefined) {
        out.startRowIndex = 0;
        out.endRowIndex = end.row + 1;
    }
    return out;
}

/**
 * Format zero-based, half-open coordinates (matching `ParsedA1Range` / `GridRange`) into valid A1
 * notation, automatically quoting sheet titles containing spaces, punctuation, digits, or apostrophes.
 * @param range Sheet name and zero-based half-open row/column indices.
 * @returns Valid A1 notation string (e.g. `"'Q1 Sales'!A1:D10"`).
 */
export function formatA1(range: Readonly<ParsedA1Range>): string {
    const prefix = range.sheetName !== undefined && range.sheetName.length > 0
        ? quoteSheetName(range.sheetName)
        : "";

    const rawStartCol = range.startColumnIndex;
    const rawEndCol = range.endColumnIndex;
    const rawStartRow = range.startRowIndex;
    const rawEndRow = range.endRowIndex;

    if (rawStartCol === undefined && rawEndCol === undefined && rawStartRow === undefined && rawEndRow === undefined) {
        if (prefix.length === 0) {
            throw validationError("invalid_range", "formatA1 requires a sheetName or row/column indices");
        }
        return prefix;
    }

    const startCol = rawStartCol !== undefined ? requireA1NonNegInt(rawStartCol, "startColumnIndex") : undefined;
    const endCol = rawEndCol !== undefined ? requireA1PosInt(rawEndCol, "endColumnIndex") : undefined;
    const startRow = rawStartRow !== undefined ? requireA1NonNegInt(rawStartRow, "startRowIndex") : undefined;
    const endRow = rawEndRow !== undefined ? requireA1PosInt(rawEndRow, "endRowIndex") : undefined;

    if (startCol !== undefined && endCol !== undefined && endCol <= startCol) {
        throw validationError("invalid_range", "endColumnIndex must be greater than startColumnIndex");
    }
    if (startRow !== undefined && endRow !== undefined && endRow <= startRow) {
        throw validationError("invalid_range", "endRowIndex must be greater than startRowIndex");
    }
    if (endCol === undefined && endRow === undefined) {
        throw validationError("invalid_range", "formatA1 requires endRowIndex or endColumnIndex when specifying start bounds");
    }

    // Per GridRange semantics, an omitted start index defaults to 0 when the matching end is bounded.
    const effStartCol = startCol !== undefined ? startCol : (endCol !== undefined ? 0 : undefined);
    const effStartRow = startRow !== undefined ? startRow : (endRow !== undefined ? 0 : undefined);

    const startPart = (effStartCol !== undefined ? columnToLetter(effStartCol) : "")
        + (effStartRow !== undefined ? (effStartRow + 1).toString() : "");
    const endPart = (endCol !== undefined ? columnToLetter(endCol - 1) : "")
        + (endRow !== undefined ? endRow.toString() : "");

    const isSingleCell = effStartCol !== undefined && endCol === effStartCol + 1
        && effStartRow !== undefined && endRow === effStartRow + 1;
    const coord = isSingleCell ? startPart : startPart + ":" + endPart;
    return prefix.length > 0 ? prefix + "!" + coord : coord;
}

/**
 * Convert a 2D cell grid (such as `ValueRange.values`) into an array of header-keyed objects.
 * @param values 2D array of `CellValue` rows.
 * @param options Optional `headerRowIndex`, `skipEmptyRows`, and `trimHeaders`.
 * @returns Array of `Record<string, CellValue>` objects, one per data row.
 */
export function toRecords(values: readonly (readonly CellValue[])[], options: Readonly<ToRecordsOptions> = {}): Record<string, CellValue>[] {
    const headerRowIndex = options.headerRowIndex ?? 0;
    if (!Number.isSafeInteger(headerRowIndex) || headerRowIndex < 0) {
        throw validationError("invalid_input", "headerRowIndex must be a non-negative integer");
    }
    if (headerRowIndex >= values.length) return [];
    const skipEmpty = options.skipEmptyRows !== false;
    const trimHeaders = options.trimHeaders !== false;

    const rawHeaders = values[headerRowIndex];
    const headers: string[] = [];
    for (let c = 0; c < rawHeaders.length; c += 1) {
        const raw = rawHeaders[c];
        let name = raw === null || raw === undefined ? "" : String(raw);
        if (trimHeaders) name = name.trim();
        headers.push(name);
    }

    const out: Record<string, CellValue>[] = [];
    for (let r = headerRowIndex + 1; r < values.length; r += 1) {
        const row = values[r];
        const record: Record<string, CellValue> = {};
        let hasMappedValue = false;
        for (let c = 0; c < headers.length; c += 1) {
            const key = headers[c];
            if (key.length === 0) continue;
            const rawVal = c < row.length ? row[c] : null;
            const val: CellValue = rawVal === undefined ? null : rawVal;
            if (val !== null && String(val).length > 0) {
                hasMappedValue = true;
            }
            if (!Object.hasOwn(record, key)) {
                record[key] = val;
            } else if (val !== null && (val !== "" || record[key] === null)) {
                record[key] = val;
            }
        }
        if (skipEmpty && !hasMappedValue) continue;
        out.push(record);
    }
    return out;
}

/**
 * Convert an array of header-keyed objects back into a 2D `CellValue[][]` grid ready for
 * `updateValues` or `appendValues`.
 * @param records Array of `Record<string, CellValue>` objects.
 * @param headers Optional explicit column order; when omitted, keys are discovered in insertion order
 *                and the header row is prepended at row 0. When provided, only data rows are returned
 *                unless you prepend `headers` yourself.
 * @returns 2D `CellValue[][]` array.
 */
export function fromRecords(records: readonly Readonly<Record<string, CellValue>>[], headers?: readonly string[]): CellValue[][] {
    if (headers !== undefined) {
        return projectRecords(records, headers);
    }
    if (records.length === 0) return [];
    const discovered: string[] = [];
    const seen = new Set<string>();
    for (const rec of records) {
        for (const key of Object.keys(rec)) {
            if (!seen.has(key)) {
                seen.add(key);
                discovered.push(key);
            }
        }
    }
    const headerRow: CellValue[] = [];
    for (const h of discovered) headerRow.push(h);
    const rows = projectRecords(records, discovered);
    const out: CellValue[][] = [headerRow];
    for (const row of rows) out.push(row);
    return out;
}

/**
 * Render a 2D `CellValue[][]` grid as a GitHub-Flavored Markdown table.
 * @param values 2D array of `CellValue` rows.
 * @param options Optional `hasHeader` (default `true`).
 * @returns Markdown table string (or `""` when `values` is empty).
 */
export function toMarkdown(values: readonly (readonly CellValue[])[], options: Readonly<ToMarkdownOptions> = {}): string {
    if (values.length === 0) return "";
    const cols = maxColumnCount(values);
    if (cols === 0) return "";

    const hasHeader = options.hasHeader !== false;
    const lines: string[] = [];
    if (hasHeader) {
        lines.push(formatMarkdownRow(values[0], cols));
    } else {
        const generated: CellValue[] = [];
        for (let c = 0; c < cols; c += 1) generated.push(columnToLetter(c));
        lines.push(formatMarkdownRow(generated, cols));
    }

    const sep: string[] = [];
    for (let c = 0; c < cols; c += 1) sep.push("---");
    lines.push("| " + sep.join(" | ") + " |");

    const startRow = hasHeader ? 1 : 0;
    for (let r = startRow; r < values.length; r += 1) {
        lines.push(formatMarkdownRow(values[r], cols));
    }
    return lines.join("\n");
}

/**
 * Render a 2D `CellValue[][]` grid as RFC-4180 CSV text (padding ragged rows to uniform width).
 * @param values 2D array of `CellValue` rows.
 * @returns CSV text with `\n` row separators.
 */
export function toCsv(values: readonly (readonly CellValue[])[]): string {
    const cols = maxColumnCount(values);
    const lines: string[] = [];
    for (const row of values) {
        const cells: string[] = [];
        for (let c = 0; c < cols; c += 1) {
            cells.push(formatCsvCell(c < row.length ? row[c] : null));
        }
        lines.push(cells.join(","));
    }
    return lines.join("\n");
}

/**
 * Search a 2D `CellValue[][]` grid for cells matching `query`, returning exact A1 addresses and
 * zero-based sheet coordinates.
 * @param values 2D array of `CellValue` rows.
 * @param query Text to match against each non-null cell's string representation.
 * @param options Optional `sheetName`, `startRowIndex`, `startColumnIndex`, `matchCase`, and `exactMatch`.
 * @returns Matching `CellMatch` entries in row-major order.
 */
export function findCells(values: readonly (readonly CellValue[])[], query: string, options: Readonly<FindCellsOptions> = {}): CellMatch[] {
    const startRow = options.startRowIndex ?? 0;
    const startCol = options.startColumnIndex ?? 0;
    if (!Number.isSafeInteger(startRow) || startRow < 0) {
        throw validationError("invalid_input", "startRowIndex must be a non-negative integer");
    }
    if (!Number.isSafeInteger(startCol) || startCol < 0) {
        throw validationError("invalid_input", "startColumnIndex must be a non-negative integer");
    }
    const maxCols = maxColumnCount(values);
    if (startRow > Number.MAX_SAFE_INTEGER - values.length) {
        throw validationError("invalid_input", "startRowIndex + row count exceeds safe integer range");
    }
    if (startCol > Number.MAX_SAFE_INTEGER - maxCols) {
        throw validationError("invalid_input", "startColumnIndex + column count exceeds safe integer range");
    }
    if (query.length === 0) return [];

    const matchCase = options.matchCase === true;
    const exactMatch = options.exactMatch === true;
    const target = matchCase ? query : foldCase(query);

    const out: CellMatch[] = [];
    for (let r = 0; r < values.length; r += 1) {
        const row = values[r];
        for (let c = 0; c < row.length; c += 1) {
            const val = row[c];
            if (val === null || val === undefined) continue;
            const text = String(val);
            const hay = matchCase ? text : foldCase(text);
            const matched = exactMatch ? hay === target : hay.includes(target);
            if (!matched) continue;
            const rowIndex = startRow + r;
            const colIndex = startCol + c;
            out.push({
                a1: formatA1({
                    sheetName: options.sheetName,
                    startRowIndex: rowIndex,
                    endRowIndex: rowIndex + 1,
                    startColumnIndex: colIndex,
                    endColumnIndex: colIndex + 1,
                }),
                rowIndex: rowIndex,
                columnIndex: colIndex,
                value: val,
            });
        }
    }
    return out;
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

function buildCommentLocation(sheet: Sheet, anchor: CommentAnchor): CommentLocation {
    const sheetTitle = sheet.properties.title;
    return {
        anchorId: anchor.anchorId,
        sheetId: sheet.properties.sheetId,
        sheetTitle: sheetTitle,
        range: cloneGridRange(anchor.range),
        a1: formatAnchorA1(sheetTitle, anchor.range),
    };
}

function cloneGridRange(range: GridRange): GridRange {
    const out: GridRange = { sheetId: range.sheetId };
    if (range.startRowIndex !== undefined) out.startRowIndex = range.startRowIndex;
    if (range.endRowIndex !== undefined) out.endRowIndex = range.endRowIndex;
    if (range.startColumnIndex !== undefined) out.startColumnIndex = range.startColumnIndex;
    if (range.endColumnIndex !== undefined) out.endColumnIndex = range.endColumnIndex;
    return out;
}

function formatAnchorA1(sheetTitle: string, range: GridRange): string {
    try {
        return formatA1({
            sheetName: sheetTitle.length > 0 ? sheetTitle : undefined,
            startRowIndex: range.startRowIndex,
            endRowIndex: range.endRowIndex,
            startColumnIndex: range.startColumnIndex,
            endColumnIndex: range.endColumnIndex,
        });
    } catch (_err) {
        return "";
    }
}

function splitSheetPrefix(
    trimmed: string,
    fullRange: string,
): { sheetName?: string; refPart?: string } {
    if (trimmed.startsWith("'")) {
        // Quoted sheet title: `'It''s Q1'!A1:B2` (doubled apostrophes escape literal `'`).
        let i = 1;
        let unquoted = "";
        let closed = false;
        while (i < trimmed.length) {
            if (trimmed[i] === "'") {
                if (i + 1 < trimmed.length && trimmed[i + 1] === "'") {
                    unquoted += "'";
                    i += 2;
                    continue;
                }
                closed = true;
                i += 1;
                break;
            }
            unquoted += trimmed[i];
            i += 1;
        }
        if (!closed) {
            throw validationError("invalid_range", "Unterminated quoted sheet name in A1 range: " + JSON.stringify(fullRange));
        }
        if (unquoted.length === 0) {
            throw validationError("invalid_range", "Quoted sheet name cannot be empty in A1 range: " + JSON.stringify(fullRange));
        }
        if (i === trimmed.length) {
            return { sheetName: unquoted };
        }
        if (trimmed[i] !== "!") {
            throw validationError("invalid_range", "Expected '!' after quoted sheet name in A1 range: " + JSON.stringify(fullRange));
        }
        return { sheetName: unquoted, refPart: trimmed.slice(i + 1) };
    }

    const bang = trimmed.indexOf("!");
    if (bang >= 0) {
        const sheetName = trimmed.slice(0, bang);
        if (sheetName.length === 0) {
            throw validationError("invalid_range", "Sheet name before '!' cannot be empty");
        }
        return { sheetName: sheetName, refPart: trimmed.slice(bang + 1) };
    }
    return { refPart: trimmed };
}

function tryParseCellToken(token: string): { col?: number; row?: number } | null {
    const match = CELL_PART_PATTERN.exec(token);
    if (match === null) return null;
    const colLetters = match[1];
    const rowDigits = match[2];
    if (colLetters === undefined && rowDigits === undefined) return null;
    const out: { col?: number; row?: number } = {};
    if (colLetters !== undefined && colLetters.length > 0) {
        if (colLetters.length > MAX_A1_COLUMN_LETTERS) return null;
        out.col = letterToColumn(colLetters);
    }
    if (rowDigits !== undefined && rowDigits.length > 0) {
        const rowNum = Number(rowDigits);
        if (!Number.isSafeInteger(rowNum) || rowNum < 1) return null;
        out.row = rowNum - 1;
    }
    return out;
}

function parseCellToken(token: string, fullRange: string): { col?: number; row?: number } {
    const parsed = tryParseCellToken(token);
    if (parsed === null) {
        throw validationError("invalid_range", "Invalid A1 cell reference: " + JSON.stringify(fullRange));
    }
    return parsed;
}

function quoteSheetName(name: string): string {
    if (isUnquotedSheetName(name)) {
        return name;
    }
    return "'" + name.replaceAll("'", "''") + "'";
}

function isUnquotedSheetName(name: string): boolean {
    return SIMPLE_SHEET_NAME.test(name) && !BOOLEAN_KEYWORD.test(name) && !looksLikeCellAddress(name);
}

function looksLikeCellAddress(name: string): boolean {
    return /^[A-Za-z]{1,3}\d+$/.test(name) || /^[Rr]\d+[Cc]\d+$/.test(name) || /^[RrCc]$/.test(name);
}

function projectRecords(records: readonly Readonly<Record<string, CellValue>>[], columns: readonly string[]): CellValue[][] {
    const out: CellValue[][] = [];
    for (const rec of records) {
        const row: CellValue[] = [];
        for (const key of columns) {
            if (!Object.hasOwn(rec, key)) {
                row.push(null);
            } else {
                const val = rec[key];
                row.push(val === undefined ? null : val);
            }
        }
        out.push(row);
    }
    return out;
}

function maxColumnCount(values: readonly (readonly CellValue[])[]): number {
    let cols = 0;
    for (const row of values) {
        if (row.length > cols) cols = row.length;
    }
    return cols;
}

function formatMarkdownRow(row: readonly CellValue[], cols: number): string {
    const cells: string[] = [];
    for (let c = 0; c < cols; c += 1) {
        const val = c < row.length ? row[c] : null;
        const text = val === null || val === undefined ? "" : String(val);
        const flat = text.replaceAll("\r\n", " ").replaceAll("\r", " ").replaceAll("\n", " ");
        cells.push(escapeMarkdownPipes(flat));
    }
    return "| " + cells.join(" | ") + " |";
}

function escapeMarkdownPipes(text: string): string {
    // Escape `|` and double any immediately preceding `\` run so `\|` cannot unescape the pipe.
    let out = "";
    let backslashes = 0;
    for (let i = 0; i < text.length; i += 1) {
        const ch = text[i];
        if (ch === "\\") {
            backslashes += 1;
            out += ch;
        } else if (ch === "|") {
            if (backslashes > 0) {
                out += "\\".repeat(backslashes);
                backslashes = 0;
            }
            out += "\\|";
        } else {
            backslashes = 0;
            out += ch;
        }
    }
    return out;
}

function formatCsvCell(cell: CellValue): string {
    if (cell === null || cell === undefined) return "";
    const text = String(cell);
    if (text.includes(",") || text.includes("\"") || text.includes("\n") || text.includes("\r")) {
        return "\"" + text.replaceAll("\"", "\"\"") + "\"";
    }
    return text;
}

function foldCase(text: string): string {
    // Fold Greek final sigma (`ς` -> `σ`) so case-insensitive matching is independent of word boundaries.
    return text.toLowerCase().replaceAll("\u03c2", "\u03c3");
}

function requireA1NonNegInt(value: number, label: string): number {
    if (!Number.isSafeInteger(value) || value < 0) {
        throw validationError("invalid_range", label + " must be a non-negative integer");
    }
    if (value >= Number.MAX_SAFE_INTEGER) {
        throw validationError("invalid_range", label + " must be less than MAX_SAFE_INTEGER");
    }
    return value;
}

function requireA1PosInt(value: number, label: string): number {
    if (!Number.isSafeInteger(value) || value < 1) {
        throw validationError("invalid_range", label + " must be a positive integer");
    }
    return value;
}
