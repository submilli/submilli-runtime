import * as secrets from "submilli:secrets";
import { label } from "submilli:test";
import {
    addComment,
    appendValues,
    batchClearValues,
    batchGetValues,
    batchUpdate,
    batchUpdateValues,
    CellValue,
    clearValues,
    columnToLetter,
    createSpreadsheet,
    deleteComment,
    deleteCommentReply,
    findCells,
    formatA1,
    fromRecords,
    getCommentLocation,
    getSheet,
    getSpreadsheet,
    getValues,
    letterToColumn,
    parseA1,
    replyToComment,
    SheetsError,
    InsertCommentUpdate,
    SheetUpdate,
    Spreadsheet,
    toCsv,
    toMarkdown,
    toRecords,
    updateCommentPost,
    updateValues,
} from "@submilli/google-sheets";

function failure(fn: () => void): string {
    try {
        fn();
        return "none";
    } catch (e: unknown) {
        if (e instanceof SheetsError) return e.code;
        if (e instanceof Error) return "error:" + e.message;
        return "other";
    }
}

function main(): void {
    label("SheetsError preserves stable code, status, and message fields");
    const err = new SheetsError("PERMISSION_DENIED", "No access", 403);
    assert(err.name === "SheetsError", "error name");
    assert(err.code === "PERMISSION_DENIED", "error code");
    assert(err.status === 403, "error status");
    assert(err.message === "No access", "error message");

    label("A1 column and range conversion helpers handle quoting, open ranges, round-trips, and bounds");
    assert(columnToLetter(0) === "A", "0 -> A");
    assert(columnToLetter(25) === "Z", "25 -> Z");
    assert(columnToLetter(26) === "AA", "26 -> AA");
    assert(columnToLetter(701) === "ZZ", "701 -> ZZ");
    assert(columnToLetter(702) === "AAA", "702 -> AAA");
    assert(letterToColumn("a") === 0, "a -> 0");
    assert(letterToColumn("Z") === 25, "Z -> 25");
    assert(letterToColumn("AA") === 26, "AA -> 26");
    assert(letterToColumn("AAA") === 702, "AAA -> 702");

    const single = parseA1("Sheet1!$B$3");
    assert(single.sheetName === "Sheet1", "single cell sheetName");
    assert(single.startRowIndex === 2 && single.endRowIndex === 3, "single cell row");
    assert(single.startColumnIndex === 1 && single.endColumnIndex === 2, "single cell col");

    const quoted = parseA1("'It''s Q1'!A2:D10");
    assert(quoted.sheetName === "It's Q1", "unescapes doubled apostrophe");
    assert(quoted.startRowIndex === 1 && quoted.endRowIndex === 10, "quoted row range");
    assert(quoted.startColumnIndex === 0 && quoted.endColumnIndex === 4, "quoted col range");

    const openCols = parseA1("Sales!A:C");
    assert(openCols.sheetName === "Sales", "open col sheet");
    assert(openCols.startColumnIndex === 0 && openCols.endColumnIndex === 3, "open col bounds");
    assert(openCols.startRowIndex === undefined && openCols.endRowIndex === undefined, "open col rows unbounded");

    const openBottom = parseA1("Sales!A2:C");
    assert(openBottom.startRowIndex === 1 && openBottom.endRowIndex === undefined, "A2:C open bottom");
    assert(openBottom.startColumnIndex === 0 && openBottom.endColumnIndex === 3, "A2:C cols");

    const openRowRight = parseA1("A2:2");
    assert(openRowRight.startRowIndex === 1 && openRowRight.endRowIndex === 2 && openRowRight.startColumnIndex === 0 && openRowRight.endColumnIndex === undefined, "A2:2 open right");
    const openColRight = parseA1("B1:5");
    assert(openColRight.startRowIndex === 0 && openColRight.endRowIndex === 5 && openColRight.startColumnIndex === 1 && openColRight.endColumnIndex === undefined, "B1:5 open right");

    const openRows = parseA1("1:5");
    assert(openRows.startRowIndex === 0 && openRows.endRowIndex === 5, "open row bounds");
    assert(openRows.startColumnIndex === undefined && openRows.endColumnIndex === undefined, "open row cols unbounded");

    // Unquoted and quoted sheet-only round-trips.
    assert(parseA1("'My Tab'").sheetName === "My Tab" && parseA1("'My Tab'").startRowIndex === undefined, "sheet-only quoted ref");
    assert(parseA1("'A1'").sheetName === "A1" && parseA1("'A1'").startRowIndex === undefined, "quoted A1 is sheetName");
    assert(parseA1("'123'").sheetName === "123" && parseA1("'123'").startRowIndex === undefined, "quoted 123 is sheetName");
    assert(parseA1("'R1C1'").sheetName === "R1C1" && parseA1("'R1C1'").startRowIndex === undefined, "quoted R1C1 is sheetName");
    assert(parseA1("Summary").sheetName === "Summary" && parseA1("Summary").startColumnIndex === undefined, "unquoted Summary is sheetName");
    assert(parseA1("Sheet1").sheetName === "Sheet1" && parseA1("Sheet1").startColumnIndex === undefined, "unquoted Sheet1 is sheetName");
    assert(parseA1("Sales_2025").sheetName === "Sales_2025" && parseA1("Sales_2025").startColumnIndex === undefined, "unquoted underscore name is sheetName");

    // formatA1 quoting and partial/one-sided bounds.
    assert(formatA1({ sheetName: "Sheet1", startRowIndex: 0, endRowIndex: 1, startColumnIndex: 0, endColumnIndex: 1 }) === "Sheet1!A1", "single cell formatA1");
    assert(formatA1({ sheetName: "It's Q1", startRowIndex: 0, endRowIndex: 5, startColumnIndex: 0, endColumnIndex: 3 }) === "'It''s Q1'!A1:C5", "quotes sheet with space and apostrophe");
    assert(formatA1({ sheetName: "A1", startRowIndex: 0, endRowIndex: 2, startColumnIndex: 0, endColumnIndex: 2 }) === "'A1'!A1:B2", "quotes sheet name that looks like a cell address");
    assert(formatA1({ sheetName: "R1C1", startRowIndex: 0, endRowIndex: 1, startColumnIndex: 0, endColumnIndex: 1 }) === "'R1C1'!A1", "quotes R1C1 sheet name");
    assert(formatA1({ sheetName: "R" }) === "'R'", "quotes single-letter R sheet name");
    assert(formatA1({ sheetName: "C" }) === "'C'", "quotes single-letter C sheet name");
    assert(formatA1({ sheetName: "2026_Budget", startRowIndex: 0, endRowIndex: 2, startColumnIndex: 0, endColumnIndex: 2 }) === "'2026_Budget'!A1:B2", "quotes digit-leading sheet name");
    assert(formatA1({ sheetName: "TRUE", startRowIndex: 0, endRowIndex: 1, startColumnIndex: 0, endColumnIndex: 1 }) === "'TRUE'!A1", "quotes boolean keyword sheet name");
    assert(formatA1({ sheetName: "Summary" }) === "Summary", "sheet-only formatA1");
    assert(formatA1({ endRowIndex: 5 }) === "1:5", "endRowIndex-only defaults startRowIndex to 0");
    assert(formatA1({ endColumnIndex: 3 }) === "A:C", "endColumnIndex-only defaults startColumnIndex to 0");
    assert(formatA1({ endRowIndex: 5, endColumnIndex: 3 }) === "A1:C5", "endRow+endCol defaults both starts to 0");
    assert(formatA1({ startRowIndex: 1, endColumnIndex: 3 }) === "A2:C", "startRow+endCol defaults startCol to 0");
    assert(formatA1({ startColumnIndex: 1, endRowIndex: 5 }) === "B1:5", "startCol+endRow defaults startRow to 0");
    assert(parseA1(formatA1({ sheetName: "Summary" })).sheetName === "Summary", "round-trip sheetName Summary");
    assert(parseA1(formatA1({ endRowIndex: 5, endColumnIndex: 3 })).endColumnIndex === 3, "round-trip A1:C5");

    label("pure tabular helpers convert records, Markdown, CSV, sheet lookups, and cell search");
    const sampleSpreadsheet: Spreadsheet = {
        spreadsheetId: "ss1",
        spreadsheetUrl: "https://docs.google.com/spreadsheets/d/ss1/edit",
        properties: { title: "Demo", locale: "en_US", autoRecalc: "ON_CHANGE", timeZone: "UTC" },
        sheets: [
            {
                properties: {
                    sheetId: 0,
                    title: "Deals",
                    index: 0,
                    sheetType: "GRID",
                    gridProperties: { rowCount: 100, columnCount: 10, frozenRowCount: 1, frozenColumnCount: 0, hideGridlines: false },
                    hidden: false,
                    rightToLeft: false,
                },
                data: [],
                merges: [],
                conditionalFormats: [],
                filterViews: [],
                protectedRanges: [],
                charts: [],
                commentAnchors: [
                    {
                        anchorId: "anc-1",
                        range: { sheetId: 0, startRowIndex: 1, endRowIndex: 2, startColumnIndex: 2, endColumnIndex: 3 },
                    },
                    {
                        anchorId: "anc-multi",
                        range: { sheetId: 0, startRowIndex: 0, endRowIndex: 3, startColumnIndex: 0, endColumnIndex: 2 },
                    },
                    {
                        anchorId: "anc-bad-bounds",
                        range: { sheetId: 0, startRowIndex: 5, endRowIndex: 2, startColumnIndex: 0, endColumnIndex: 1 },
                    },
                ],
            },
            {
                properties: {
                    sheetId: 42,
                    title: "Summary",
                    index: 1,
                    sheetType: "GRID",
                    hidden: false,
                    rightToLeft: false,
                },
                data: [],
                merges: [],
                conditionalFormats: [],
                filterViews: [],
                protectedRanges: [],
                charts: [],
                commentAnchors: [],
            },
            {
                properties: {
                    sheetId: 99,
                    title: "",
                    index: 2,
                    sheetType: "GRID",
                    hidden: false,
                    rightToLeft: false,
                },
                data: [],
                merges: [],
                conditionalFormats: [],
                filterViews: [],
                protectedRanges: [],
                charts: [],
                commentAnchors: [
                    {
                        anchorId: "anc-untitled-cell",
                        range: { sheetId: 99, startRowIndex: 0, endRowIndex: 1, startColumnIndex: 0, endColumnIndex: 1 },
                    },
                    {
                        anchorId: "anc-untitled-sheet",
                        range: { sheetId: 99 },
                    },
                ],
            },
        ],
        namedRanges: [],
        commentsViewMode: "COMMENTS_VIEW_MODE_INCLUDED",
        comments: [
            {
                commentId: "c-1",
                anchorId: "anc-1",
                plainTextQuote: "42000",
                status: "OPEN",
                headPost: {
                    postId: "p-1",
                    content: "Check this total",
                    contentHtml: "Check this total",
                    author: { displayName: "Ada", anonymous: false, me: true },
                    createTime: "2026-12-01T00:00:00Z",
                    updateTime: "2026-12-01T00:00:00Z",
                    deleted: false,
                    fromImportedSpreadsheet: false,
                    fromCopiedSpreadsheet: false,
                },
                replies: [],
            },
            {
                commentId: "c-unanchored",
                anchorId: "",
                plainTextQuote: "",
                status: "OPEN",
                headPost: {
                    postId: "p-2",
                    content: "General note",
                    contentHtml: "General note",
                    author: { displayName: "Ada", anonymous: false, me: true },
                    createTime: "2026-12-01T00:00:00Z",
                    updateTime: "2026-12-01T00:00:00Z",
                    deleted: false,
                    fromImportedSpreadsheet: false,
                    fromCopiedSpreadsheet: false,
                },
                replies: [],
            },
        ],
    };
    assert(getSheet(sampleSpreadsheet, "Deals")?.properties.sheetId === 0, "getSheet by title");
    assert(getSheet(sampleSpreadsheet, 42)?.properties.title === "Summary", "getSheet by numeric sheetId");
    assert(getSheet(sampleSpreadsheet, "Missing") === null, "getSheet returns null when absent");
    const loc = getCommentLocation(sampleSpreadsheet, sampleSpreadsheet.comments[0]);
    assert(loc !== null && loc.sheetId === 0 && loc.sheetTitle === "Deals" && loc.a1 === "Deals!C2", "getCommentLocation resolves sheet and A1 address");
    const multiLoc = getCommentLocation(sampleSpreadsheet, "anc-multi");
    assert(multiLoc !== null && multiLoc.a1 === "Deals!A1:B3", "getCommentLocation formats multi-cell ranges");
    const untitledCellLoc = getCommentLocation(sampleSpreadsheet, "anc-untitled-cell");
    assert(untitledCellLoc !== null && untitledCellLoc.sheetId === 99 && untitledCellLoc.a1 === "A1", "getCommentLocation formats untitled cell anchor without sheet prefix");
    const untitledSheetLoc = getCommentLocation(sampleSpreadsheet, "anc-untitled-sheet");
    assert(untitledSheetLoc !== null && untitledSheetLoc.a1 === "", "getCommentLocation returns empty a1 for untitled whole-sheet anchor");
    const badBoundsLoc = getCommentLocation(sampleSpreadsheet, "anc-bad-bounds");
    assert(badBoundsLoc !== null && badBoundsLoc.a1 === "", "getCommentLocation returns empty a1 for malformed range bounds");
    assert(getCommentLocation(sampleSpreadsheet, sampleSpreadsheet.comments[1]) === null, "getCommentLocation returns null for unanchored CommentThread");
    assert(getCommentLocation(sampleSpreadsheet, "missing") === null, "getCommentLocation returns null for unknown anchor");
    assert(getCommentLocation(sampleSpreadsheet, "") === null, "getCommentLocation returns null for empty anchor");

    const grid: readonly (readonly CellValue[])[] = [
        [" Name ", "Amount", "Active", "Notes"],
        ["Acme, Inc.", 1200, true, "Pipe \\| and | and \"quotes\""],
        [null, "", null],
        ["ΟΔΟΣ", 450, false, "Line1\nLine2"],
    ];
    const records = toRecords(grid);
    assert(records.length === 2, "toRecords skips empty row");
    assert(records[0]["Name"] === "Acme, Inc." && records[0]["Amount"] === 1200 && records[0]["Active"] === true, "record 0 typed values");
    assert(records[1]["Name"] === "ΟΔΟΣ" && records[1]["Active"] === false, "record 1 typed values");
    assert(toRecords(grid, { skipEmptyRows: false }).length === 3, "skipEmptyRows: false keeps empty row");
    assert(toRecords(grid, { headerRowIndex: 99 }).length === 0, "out-of-bounds headerRowIndex returns []");
    assert(toRecords([["Name", ""], [null, "orphan-in-blank-col"]]).length === 0, "row with data only in blank-header column is skipped");
    const dupHeader = toRecords([["Name", "Name"], ["Alice"]]);
    assert(dupHeader.length === 1 && dupHeader[0]["Name"] === "Alice", "duplicate header missing second cell does not clobber first");
    const dupHeaderEmpty = toRecords([["Name", "Name", "City"], ["Alice", "", "NYC"]]);
    assert(dupHeaderEmpty.length === 1 && dupHeaderEmpty[0]["Name"] === "Alice", "duplicate header interior empty string does not clobber populated first cell");
    const untrimmed = toRecords([[" Name "], ["Bob"]], { trimHeaders: false });
    assert(untrimmed.length === 1 && untrimmed[0][" Name "] === "Bob", "trimHeaders: false preserves whitespace in header keys");

    const roundTripped = fromRecords(records);
    assert(roundTripped.length === 3 && roundTripped[0][0] === "Name" && roundTripped[1][1] === 1200, "fromRecords infers headers");
    assert(fromRecords([]).length === 0, "fromRecords empty input returns []");
    const explicitRows = fromRecords(records, ["Amount", "constructor", "Name"]);
    assert(explicitRows.length === 2 && explicitRows[0][0] === 1200 && explicitRows[0][1] === null && explicitRows[0][2] === "Acme, Inc.", "fromRecords respects explicit headers and ignores prototype properties");

    const md = toMarkdown(grid);
    assert(md.includes("|  Name  | Amount | Active | Notes |"), "markdown header row");
    assert(md.includes("Pipe \\\\\\| and \\| and \"quotes\""), "markdown escapes backslash before pipe and bare pipe");
    assert(md.includes("Line1 Line2"), "markdown flattens newlines");
    const mdNoHeader = toMarkdown([[1, 2]], { hasHeader: false });
    assert(mdNoHeader.startsWith("| A | B |\n| --- | --- |\n| 1 | 2 |"), "toMarkdown hasHeader: false synthesizes A, B headers");
    assert(toMarkdown([]) === "", "toMarkdown empty input returns empty string");

    const csv = toCsv(grid);
    assert(csv.includes("\"Acme, Inc.\",1200,true,\"Pipe \\| and | and \"\"quotes\"\"\""), "RFC-4180 CSV escaping");
    assert(csv.includes("\n,,,\n"), "toCsv pads ragged rows to max column width");

    const foundSigma = findCells(grid, "οδος", { sheetName: "Deals" });
    assert(foundSigma.length === 1 && foundSigma[0].a1 === "Deals!A4" && foundSigma[0].rowIndex === 3 && foundSigma[0].columnIndex === 0, "findCells handles Greek final sigma and sheet A1");
    const foundOffset = findCells(grid, "1200", { sheetName: "Q1 Sales", startRowIndex: 5, startColumnIndex: 2, exactMatch: true });
    assert(foundOffset.length === 1 && foundOffset[0].a1 === "'Q1 Sales'!D7", "findCells applies startRow/startCol offsets and quoting");
    const foundBool = findCells(grid, "FALSE");
    assert(foundBool.length === 1 && foundBool[0].value === false, "findCells matches boolean cells");
    assert(findCells(grid, "acme", { matchCase: true }).length === 0, "findCells respects matchCase: true");
    assert(findCells(grid, "").length === 0, "findCells empty query returns []");
    assert(failure(() => { findCells(grid, "", { startRowIndex: -1 }); }) === "invalid_input", "findCells validates startRowIndex even when query is empty");

    label("validation rejects invalid IDs, URLs, colors, ranges, and patches before network");
    assert(failure(() => { getSpreadsheet(""); }) === "invalid_spreadsheet_id", "empty id rejected");
    assert(failure(() => { getSpreadsheet("https://"); }) === "invalid_spreadsheet_id", "malformed URL rejected");
    assert(failure(() => { getSpreadsheet("http://docs.google.com/spreadsheets/d/abc/edit"); }) === "invalid_spreadsheet_id", "http scheme rejected");
    assert(failure(() => { getSpreadsheet("https://docs.google.com:8443/spreadsheets/d/abc/edit"); }) === "invalid_spreadsheet_id", "non-default port rejected");
    assert(failure(() => { getSpreadsheet("https://docs.google.com/spreadsheets/d/e/2PACX-1vPub/pubhtml"); }) === "invalid_spreadsheet_id", "published /d/e/ URL rejected");
    assert(failure(() => { getSpreadsheet("https://docs.google.com/spreadsheets/d/e/"); }) === "invalid_spreadsheet_id", "trailing /d/e/ URL rejected");
    assert(failure(() => { getSpreadsheet("https://docs.google.com/document/d/abc/edit"); }) === "invalid_spreadsheet_id", "Google Docs URL rejected");
    assert(failure(() => { getSpreadsheet("../secret"); }) === "invalid_spreadsheet_id", "path traversal rejected");

    assert(failure(() => { createSpreadsheet("   "); }) === "invalid_input", "blank title rejected");
    assert(failure(() => {
        createSpreadsheet("Report", { sheets: [{ title: "Data" }, { title: "data" }] });
    }) === "invalid_input", "duplicate sheet titles rejected before network");
    assert(failure(() => {
        createSpreadsheet("Report", { sheets: [{ title: "Data", headerBackground: "not-hex" }] });
    }) === "invalid_color", "invalid headerBackground rejected before network");
    assert(failure(() => {
        createSpreadsheet("Report", { sheets: [{ title: "Data", rows: [[Number.NaN]] }] });
    }) === "invalid_input", "NaN cell value rejected before network");

    assert(failure(() => { getValues("ss1", "   "); }) === "invalid_input", "empty getValues range rejected");
    assert(failure(() => { getValues("ss1", ".."); }) === "invalid_range", "dot-segment getValues range rejected");
    assert(failure(() => { batchGetValues("ss1", []); }) === "invalid_input", "empty batchGetValues ranges rejected");
    assert(failure(() => { updateValues("ss1", "A1", [[Number.POSITIVE_INFINITY]]); }) === "invalid_input", "Infinity in updateValues rejected");
    assert(failure(() => { batchUpdateValues("ss1", []); }) === "empty_updates", "empty batchUpdateValues rejected");
    assert(failure(() => { appendValues("ss1", "A:A", []); }) === "invalid_input", "empty appendValues rows rejected");
    assert(failure(() => { clearValues("ss1", ""); }) === "invalid_input", "empty clearValues range rejected");
    assert(failure(() => { batchClearValues("ss1", []); }) === "invalid_input", "empty batchClearValues ranges rejected");

    assert(failure(() => { batchUpdate("ss1", []); }) === "empty_updates", "empty batchUpdate rejected");
    assert(failure(() => {
        const comment: InsertCommentUpdate = { kind: "insertComment", coordinate: { sheetId: 0, rowIndex: 0, columnIndex: 0 }, content: "note" };
        comment.coordinate.rowIndex = -1;
        batchUpdate("ss1", [comment]);
    }) === "invalid_input", "batchUpdate validates the edited comment coordinate");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "updateSpreadsheetProperties", properties: {} }];
        batchUpdate("ss1", bad);
    }) === "empty_patch", "empty updateSpreadsheetProperties rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "repeatCell", range: { sheetId: 0, startRowIndex: 0, endRowIndex: 0 }, cell: { note: "x" } }];
        batchUpdate("ss1", bad);
    }) === "invalid_range", "endRowIndex: 0 rejected with invalid_range");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "repeatCell", range: { sheetId: 0, startRowIndex: 2, endRowIndex: 2 }, cell: { note: "x" } }];
        batchUpdate("ss1", bad);
    }) === "invalid_range", "empty GridRange rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "repeatCell", range: { sheetId: 0 }, cell: { format: { padding: {} } } }];
        batchUpdate("ss1", bad);
    }) === "empty_patch", "empty padding object rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "repeatCell", range: { sheetId: 0 }, cell: { value: "x", formula: "=1+1" } }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "value and formula together rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "updateCells", rows: [[{ value: "x" }]] }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "updateCells without start or range rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "updateCells", start: { sheetId: 0, rowIndex: 0, columnIndex: 0 }, rows: [[]] }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "updateCells with empty inner row rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "updateCells", start: { sheetId: 0, rowIndex: 0, columnIndex: 0 }, rows: [[{}]] }];
        batchUpdate("ss1", bad);
    }) === "empty_patch", "updateCells with empty cell object rejected with empty_patch");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "updateCells", start: { sheetId: 0, rowIndex: 0, columnIndex: 0 }, rows: [[{ value: "a" }, { value: "b", note: "n" }]] }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "updateCells heterogeneous masks rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "updateBorders", range: { sheetId: 0 } }];
        batchUpdate("ss1", bad);
    }) === "empty_patch", "updateBorders with no sides rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "pasteData", coordinate: { sheetId: 0, rowIndex: 0, columnIndex: 0 }, data: "a,b" }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "pasteData without html or delimiter rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "pasteData", coordinate: { sheetId: 0, rowIndex: 0, columnIndex: 0 }, data: "<b>a</b>", html: true, delimiter: "," }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "pasteData with both html and delimiter rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "pasteData", coordinate: { sheetId: 0, rowIndex: 0, columnIndex: 0 }, data: "a", delimiter: "" }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "pasteData with empty delimiter rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "findReplace", find: "a", replacement: "b", sheetId: 0, allSheets: true }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "findReplace multiple scopes rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "findReplace", find: "a", replacement: "b", allSheets: false }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "findReplace allSheets: false without range/sheetId rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "insertDimension", range: { sheetId: 0, dimension: "ROWS", startIndex: 0 } }];
        batchUpdate("ss1", bad);
    }) === "invalid_range", "insertDimension missing endIndex rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "deleteDuplicates", range: { sheetId: 0 }, comparisonColumns: [{ sheetId: 0, dimension: "ROWS", startIndex: 0, endIndex: 1 }] }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "deleteDuplicates ROWS comparisonColumn rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "textToColumns", source: { sheetId: 0 }, delimiterType: "CUSTOM" }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "CUSTOM textToColumns without delimiter rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "textToColumns", source: { sheetId: 0 }, delimiterType: "COMMA", delimiter: "|" }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "non-CUSTOM textToColumns with delimiter rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "addConditionalFormatRule", ranges: [{ sheetId: 0 }], condition: { type: "NOT_BLANK" }, format: { backgroundColor: null } }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "conditional format rule with null clear rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{
            kind: "updateConditionalFormatRule",
            sheetId: 0,
            index: 0,
            newIndex: 1,
            rule: { ranges: [{ sheetId: 0 }], condition: { type: "NOT_BLANK" }, format: { backgroundColor: "#fff" } },
        }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "updateConditionalFormatRule with both rule and newIndex rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{
            kind: "updateConditionalFormatRule",
            sheetId: 0,
            index: 0,
            rule: { ranges: [{ sheetId: 9 }], condition: { type: "NOT_BLANK" }, format: { backgroundColor: "#fff" } },
        }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "updateConditionalFormatRule mismatched rule range sheetId rejected");
    assert(failure(() => {
        const bad: SheetUpdate[] = [{ kind: "setDataValidation", range: { sheetId: 0 }, rule: { condition: { type: "DATE_EQ", values: [{ userEnteredValue: "1", relativeDate: "TODAY" }] } } }];
        batchUpdate("ss1", bad);
    }) === "invalid_input", "ConditionValue with both userEnteredValue and relativeDate rejected");

    // A1 parser/formatter edge rejections.
    assert(failure(() => { parseA1("B2:A1"); }) === "invalid_range", "inverted A1 range rejected");
    assert(failure(() => { parseA1("'unterminated!A1"); }) === "invalid_range", "unterminated quote rejected");
    assert(failure(() => { parseA1("''!A1"); }) === "invalid_range", "empty quoted sheet name rejected");
    assert(failure(() => { parseA1("A$"); }) === "invalid_range", "trailing $ rejected");
    assert(failure(() => { parseA1("$$1:$$5"); }) === "invalid_range", "double $$ rejected");
    assert(failure(() => { parseA1("A:5"); }) === "invalid_range", "mixed col-only/row-only range rejected");
    assert(failure(() => { parseA1("Sheet1!A"); }) === "invalid_range", "bare column after ! rejected");
    assert(failure(() => { parseA1("A0"); }) === "invalid_range", "invalid A0 cell address rejected (not treated as sheet name)");
    assert(failure(() => { parseA1("A9007199254740992"); }) === "invalid_range", "overflowed cell row rejected");
    assert(failure(() => { parseA1("R1C1"); }) === "invalid_range", "unquoted R1C1 rejected");
    assert(failure(() => { parseA1("R"); }) === "invalid_range", "unquoted R rejected");
    assert(failure(() => { parseA1("C"); }) === "invalid_range", "unquoted C rejected");
    assert(failure(() => { parseA1("TRUE"); }) === "invalid_range", "unquoted boolean TRUE rejected");
    assert(failure(() => { formatA1({ startColumnIndex: 1 }); }) === "invalid_range", "formatA1 start-only without end rejected");
    assert(failure(() => { formatA1({ startRowIndex: Number.MAX_SAFE_INTEGER, endColumnIndex: 1 }); }) === "invalid_range", "formatA1 MAX_SAFE_INTEGER startRowIndex overflow rejected");
    assert(failure(() => { formatA1({ startColumnIndex: Number.MAX_SAFE_INTEGER, endRowIndex: 1 }); }) === "invalid_range", "formatA1 MAX_SAFE_INTEGER startColumnIndex overflow rejected");
    assert(failure(() => { letterToColumn("ZZZZZZZZZZZZ"); }) === "invalid_input", "column overflow rejected");
    assert(failure(() => { columnToLetter(-1); }) === "invalid_input", "negative column index rejected");
    assert(failure(() => { columnToLetter(Number.MAX_SAFE_INTEGER); }) === "invalid_input", "MAX_SAFE_INTEGER column index overflow rejected");

    label("native comment options and mutations validate client-side before network");
    assert(failure(() => {
        getSpreadsheet("ss1", { includeComments: true, commentsViewMode: "COMMENTS_VIEW_MODE_OMITTED" });
    }) === "invalid_input", "includeComments: true conflicts with COMMENTS_VIEW_MODE_OMITTED");
    assert(failure(() => {
        getSpreadsheet("ss1", { includeComments: true, commentsViewMode: "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS" });
    }) === "invalid_input", "includeComments: true conflicts with COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS");
    assert(failure(() => {
        getSpreadsheet("ss1", { includeComments: false, commentsViewMode: "COMMENTS_VIEW_MODE_INCLUDED" });
    }) === "invalid_input", "includeComments: false conflicts with COMMENTS_VIEW_MODE_INCLUDED");
    assert(failure(() => {
        getSpreadsheet("ss1", { includeComments: false, commentsViewMode: "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS" });
    }) === "invalid_input", "includeComments: false conflicts with COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS");
    assert(failure(() => {
        addComment("ss1", { sheetId: -1, rowIndex: 0, columnIndex: 0 }, "Check");
    }) === "invalid_input", "addComment rejects negative sheetId");
    assert(failure(() => {
        addComment("ss1", { sheetId: 0, rowIndex: 0, columnIndex: 0 }, "   ");
    }) === "invalid_input", "addComment rejects blank content");
    assert(failure(() => {
        addComment("ss1", { sheetId: 0, rowIndex: 0, columnIndex: 0 }, "🚀".repeat(513));
    }) === "invalid_input", "addComment rejects content over 2048 UTF-8 bytes");
    assert(failure(() => {
        addComment("ss1", { sheetId: 0, rowIndex: 0, columnIndex: 0 }, "a".repeat(2045) + "🚀");
    }) === "invalid_input", "addComment rejects 2049 UTF-8 bytes");
    assert(failure(() => {
        addComment("ss1", { sheetId: 0, rowIndex: 0, columnIndex: 0 }, "a".repeat(2046) + "\ud800");
    }) === "invalid_input", "addComment counts lone surrogate as 3 UTF-8 bytes");
    assert(failure(() => {
        replyToComment("ss1", "   ", { content: "hi" });
    }) === "invalid_input", "replyToComment rejects blank commentId");
    assert(failure(() => {
        replyToComment("ss1", "c-1", {});
    }) === "invalid_input", "replyToComment requires content or commentAction");
    assert(failure(() => {
        replyToComment("ss1", "c-1", { commentAction: "RESOLVE", assigneeEmail: "a@example.com" });
    }) === "invalid_input", "replyToComment rejects assigneeEmail combined with commentAction");
    assert(failure(() => {
        batchUpdate("ss1", [{ kind: "updateCommentPost", commentId: "c-1", postId: "   ", content: "updated" }]);
    }) === "invalid_input", "updateCommentPost rejects blank postId");
    assert(failure(() => {
        updateCommentPost("ss1", "", "p-1", "updated");
    }) === "invalid_input", "updateCommentPost helper rejects empty commentId");
    assert(failure(() => {
        updateCommentPost("ss1", "c-1", "", "updated");
    }) === "invalid_input", "updateCommentPost helper rejects empty postId");
    assert(failure(() => {
        updateCommentPost("ss1", "c-1", "p-1", "   ");
    }) === "invalid_input", "updateCommentPost helper rejects blank content");
    assert(failure(() => {
        updateCommentPost("ss1", "c-1", "p-1", "a".repeat(2045) + "🚀");
    }) === "invalid_input", "updateCommentPost helper rejects content over 2048 UTF-8 bytes");
    assert(failure(() => {
        batchUpdate("ss1", [{ kind: "deleteComment", commentId: "" }]);
    }) === "invalid_input", "deleteComment rejects empty commentId");
    assert(failure(() => {
        deleteComment("ss1", "   ");
    }) === "invalid_input", "deleteComment helper rejects blank commentId");
    assert(failure(() => {
        batchUpdate("ss1", [{ kind: "deleteCommentReply", commentId: "c-1", postId: "" }]);
    }) === "invalid_input", "deleteCommentReply rejects empty postId");
    assert(failure(() => {
        deleteCommentReply("ss1", "   ", "p-1");
    }) === "invalid_input", "deleteCommentReply helper rejects blank commentId");
    assert(failure(() => {
        deleteCommentReply("ss1", "c-1", "   ");
    }) === "invalid_input", "deleteCommentReply helper rejects blank postId");

    label("unbound access token is reported before any HTTP request");
    if (secrets.get("GOOGLE_ACCESS_TOKEN") === undefined) {
        assert(failure(() => { getSpreadsheet("1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms"); }) === "missing_token", "missing token for raw ID");
        assert(
            failure(() => { getSpreadsheet("https://docs.google.com/spreadsheets/d/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms/edit#gid=0"); }) === "missing_token",
            "missing token for Sheets URL",
        );
    }
}
