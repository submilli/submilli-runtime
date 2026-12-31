/**
 * Public TypeScript types for `@submilli/google-sheets`.
 *
 * Covers the Google Sheets REST API v4 (`https://sheets.googleapis.com/v4/`):
 * - Full typed `Spreadsheet`, `Sheet`, `GridData`, `CellData`, `CellFormat`, filters,
 *   named ranges, conditional format rules, protected ranges, embedded charts, and
 *   native cell-anchored comments
 * - Fast typed `ValueRange` reads/writes (`CellValue = string | number | boolean | null`)
 * - Strongly-typed `SheetUpdate` discriminated union for `batchUpdate` with automatic
 *   Google `fields` mask computation, `null` clearing on clearable fields, and native
 *   comment thread mutations
 * - Pure in-memory helpers (`toRecords`, `fromRecords`, `toMarkdown`, `toCsv`, `findCells`,
 *   `getCommentLocation`, A1 notation <-> zero-based `GridRange` conversion)
 */

// ---------------------------------------------------------------------------
// Core primitives
// ---------------------------------------------------------------------------

/** CSS hex color string (`"#RRGGBB"` or `"#RGB"`), e.g. `"#1a73e8"`. */
export type ColorHex = string;

/** Typed scalar value stored in or written to a spreadsheet cell. */
export type CellValue = string | number | boolean | null;

/** Major dimension for 2D value arrays and row/column operations. */
export type Dimension = "ROWS" | "COLUMNS";

/** Controls how input values are interpreted by Google Sheets on write. */
export type ValueInputOption = "RAW" | "USER_ENTERED";

/** Controls how values are rendered when reading from Google Sheets. */
export type ValueRenderOption = "FORMATTED_VALUE" | "UNFORMATTED_VALUE" | "FORMULA";

/** Controls how dates, times, and durations are rendered when reading. */
export type DateTimeRenderOption = "SERIAL_NUMBER" | "FORMATTED_STRING";

/** Controls how appended values interact with existing data below a table. */
export type InsertDataOption = "OVERWRITE" | "INSERT_ROWS";

/** Horizontal text alignment inside a cell. */
export type HorizontalAlign = "LEFT" | "CENTER" | "RIGHT";

/** Vertical text alignment inside a cell. */
export type VerticalAlign = "TOP" | "MIDDLE" | "BOTTOM";

/** Text wrapping behavior inside a cell. */
export type WrapStrategy = "OVERFLOW_CELL" | "CLIP" | "WRAP";

/** Cell border line style. */
export type BorderStyle =
    | "DOTTED"
    | "DASHED"
    | "SOLID"
    | "SOLID_MEDIUM"
    | "SOLID_THICK"
    | "NONE"
    | "DOUBLE";

/** Number format category. */
export type NumberFormatType =
    | "TEXT"
    | "NUMBER"
    | "PERCENT"
    | "CURRENCY"
    | "DATE"
    | "TIME"
    | "DATE_TIME"
    | "SCIENTIFIC";

/** Sort direction for ranges and filters. */
export type SortOrder = "ASCENDING" | "DESCENDING";

/** Merge strategy for `mergeCells`. */
export type MergeType = "MERGE_ALL" | "MERGE_COLUMNS" | "MERGE_ROWS";

/** How Google Sheets returns comment threads in `getSpreadsheet` and `batchUpdate`. */
export type CommentsViewMode =
    | "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS"
    | "COMMENTS_VIEW_MODE_OMITTED"
    | "COMMENTS_VIEW_MODE_INCLUDED";

/** Status of a Google Sheets comment thread. */
export type CommentThreadStatus = "OPEN" | "RESOLVED";

/** Action attached to a comment reply post. */
export type CommentAction = "RESOLVE" | "REOPEN";

/** Overall status of comment updates in a `batchUpdate` response. */
export type CommentUpdateState =
    | "COMMENT_UPDATE_STATE_UNSPECIFIED"
    | "NO_UPDATES_REQUESTED"
    | "ALL_SAVED"
    | "ALL_FAILED_UNKNOWN_REASON";

/** Paste behavior for `copyPaste`, `cutPaste`, and `pasteData`. */
export type PasteType =
    | "PASTE_NORMAL"
    | "PASTE_VALUES"
    | "PASTE_FORMAT"
    | "PASTE_NO_BORDERS"
    | "PASTE_FORMULA"
    | "PASTE_DATA_VALIDATION"
    | "PASTE_CONDITIONAL_FORMATTING";

/** Orientation transformation during paste. */
export type PasteOrientation = "NORMAL" | "TRANSPOSE";

/** Delimiter choice for `textToColumns`. */
export type DelimiterType = "COMMA" | "SEMICOLON" | "PERIOD" | "SPACE" | "CUSTOM" | "AUTODETECT";

/** Basic chart type for `addChart` and `updateChartSpec`. */
export type BasicChartType = "BAR" | "LINE" | "AREA" | "COLUMN" | "SCATTER" | "COMBO" | "STEPPED_AREA";

/** Legend placement for charts. */
export type ChartLegendPosition = "BOTTOM_LEGEND" | "LEFT_LEGEND" | "RIGHT_LEGEND" | "TOP_LEGEND" | "NO_LEGEND";

/** Stacking mode for charts. */
export type ChartStackedType = "NOT_STACKED" | "STACKED" | "PERCENT_STACKED";

/** Recalculation interval for volatile functions. */
export type RecalculationInterval = "ON_CHANGE" | "MINUTE" | "HOUR";

/** Condition operator for data validation, filters, and conditional formatting. */
export type ConditionType =
    | "NUMBER_GREATER"
    | "NUMBER_GREATER_THAN_EQ"
    | "NUMBER_LESS"
    | "NUMBER_LESS_THAN_EQ"
    | "NUMBER_EQ"
    | "NUMBER_NOT_EQ"
    | "NUMBER_BETWEEN"
    | "NUMBER_NOT_BETWEEN"
    | "TEXT_CONTAINS"
    | "TEXT_NOT_CONTAINS"
    | "TEXT_STARTS_WITH"
    | "TEXT_ENDS_WITH"
    | "TEXT_EQ"
    | "TEXT_NOT_EQ"
    | "TEXT_IS_EMAIL"
    | "TEXT_IS_URL"
    | "DATE_EQ"
    | "DATE_NOT_EQ"
    | "DATE_BEFORE"
    | "DATE_AFTER"
    | "DATE_ON_OR_BEFORE"
    | "DATE_ON_OR_AFTER"
    | "DATE_BETWEEN"
    | "DATE_NOT_BETWEEN"
    | "DATE_IS_VALID"
    | "ONE_OF_RANGE"
    | "ONE_OF_LIST"
    | "BLANK"
    | "NOT_BLANK"
    | "CUSTOM_FORMULA"
    | "BOOLEAN"
    | "FILTER_EXPRESSION";

// ---------------------------------------------------------------------------
// Grid coordinates & A1 ranges
// ---------------------------------------------------------------------------

/** Zero-based cell coordinate on a specific sheet. */
export interface GridCoordinate {
    /** Numeric sheet ID (from `sheet.properties.sheetId`). */
    sheetId: number;
    /** Zero-based row index. */
    rowIndex: number;
    /** Zero-based column index. */
    columnIndex: number;
}

/** Zero-based, half-open cell range `[start, end)` on a specific sheet. */
export interface GridRange {
    /** Numeric sheet ID (from `sheet.properties.sheetId`). */
    sheetId: number;
    /** Inclusive zero-based start row index (unbounded from top if omitted). */
    startRowIndex?: number;
    /** Exclusive zero-based end row index (unbounded at bottom if omitted). */
    endRowIndex?: number;
    /** Inclusive zero-based start column index (unbounded from left if omitted). */
    startColumnIndex?: number;
    /** Exclusive zero-based end column index (unbounded at right if omitted). */
    endColumnIndex?: number;
}

/** Zero-based, half-open range of rows or columns on a specific sheet. */
export interface DimensionRange {
    /** Numeric sheet ID. */
    sheetId: number;
    /** Whether this range spans `"ROWS"` or `"COLUMNS"`. */
    dimension: Dimension;
    /** Inclusive zero-based start index (unbounded if omitted). */
    startIndex?: number;
    /** Exclusive zero-based end index (unbounded if omitted). */
    endIndex?: number;
}

/** Parsed representation of an A1 notation range such as `'Q1 Sales'!A1:D10`. */
export interface ParsedA1Range {
    /** Optional unquoted sheet title (omitted when the A1 reference has no sheet prefix). */
    sheetName?: string;
    /** Inclusive zero-based start row index (omitted for full-column references like `A:C`). */
    startRowIndex?: number;
    /** Exclusive zero-based end row index (omitted for open-ended references like `A2:C`). */
    endRowIndex?: number;
    /** Inclusive zero-based start column index (omitted for full-row references like `1:5`). */
    startColumnIndex?: number;
    /** Exclusive zero-based end column index (omitted for open-ended row references). */
    endColumnIndex?: number;
}

// ---------------------------------------------------------------------------
// Read model — Spreadsheet, Sheet, GridData, Cells & Formatting
// ---------------------------------------------------------------------------

/** Complete Google Spreadsheet resource returned by `getSpreadsheet` and `createSpreadsheet`. */
export interface Spreadsheet {
    /** Unique spreadsheet ID (same as Google Drive `file.id`). */
    spreadsheetId: string;
    /** Direct browser URL of the spreadsheet. */
    spreadsheetUrl: string;
    /** Spreadsheet-level metadata (title, locale, timeZone, recalculation). */
    properties: SpreadsheetProperties;
    /** Ordered list of worksheet tabs in the spreadsheet. */
    sheets: Sheet[];
    /** Named ranges defined in the spreadsheet. */
    namedRanges: NamedRange[];
    /** Comments view mode applied to this snapshot. */
    commentsViewMode: CommentsViewMode;
    /** Comment threads in this spreadsheet (populated when comments are included). */
    comments: CommentThread[];
}

/** Spreadsheet-level metadata properties. */
export interface SpreadsheetProperties {
    /** Spreadsheet title. */
    title: string;
    /** Locale identifier (e.g. `"en_US"`). */
    locale: string;
    /** Auto-recalculation interval (`"ON_CHANGE"`, `"MINUTE"`, `"HOUR"`). */
    autoRecalc: string;
    /** IANA time zone (e.g. `"America/New_York"`). */
    timeZone: string;
}

/** A single worksheet tab inside a `Spreadsheet`. */
export interface Sheet {
    /** Tab metadata (sheetId, title, index, grid size, frozen rows/cols, tab color). */
    properties: SheetProperties;
    /** Populated grid data ranges (present when `includeGridData: true`). */
    data: GridData[];
    /** Merged cell ranges on this sheet. */
    merges: GridRange[];
    /** Conditional formatting rules on this sheet. */
    conditionalFormats: ConditionalFormatRule[];
    /** Named filter views on this sheet. */
    filterViews: FilterView[];
    /** Protected cell or sheet ranges on this sheet. */
    protectedRanges: ProtectedRange[];
    /** Basic filter active on this sheet, if any. */
    basicFilter?: BasicFilter;
    /** Embedded charts anchored on this sheet. */
    charts: EmbeddedChart[];
    /** Comment anchors on this sheet (populated when comments are included). */
    commentAnchors: CommentAnchor[];
}

/** Worksheet tab properties. */
export interface SheetProperties {
    /** Numeric sheet ID used by `GridRange` and `DimensionRange`. */
    sheetId: number;
    /** Visible tab title. */
    title: string;
    /** Zero-based position of the tab in the tab bar. */
    index: number;
    /** Sheet kind (`"GRID"`, `"OBJECT"`, `"DATA_SOURCE"`). */
    sheetType: string;
    /** Grid dimensions and freeze settings (present on `GRID` sheets). */
    gridProperties?: GridProperties;
    /** True when the tab is hidden in the UI. */
    hidden: boolean;
    /** Tab highlight color as `#RRGGBB`, if set. */
    tabColor?: ColorHex;
    /** True when the sheet uses right-to-left layout. */
    rightToLeft: boolean;
}

/** Grid dimensions and frozen row/column counts for a worksheet. */
export interface GridProperties {
    /** Total number of rows in the grid. */
    rowCount: number;
    /** Total number of columns in the grid. */
    columnCount: number;
    /** Number of frozen header rows at the top. */
    frozenRowCount: number;
    /** Number of frozen columns on the left. */
    frozenColumnCount: number;
    /** True when gridlines are hidden. */
    hideGridlines: boolean;
}

/** A contiguous block of cell data returned when `includeGridData: true`. */
export interface GridData {
    /** Zero-based starting row index of `rowData`. */
    startRow: number;
    /** Zero-based starting column index of each row's `values`. */
    startColumn: number;
    /** Rows of `CellData`. */
    rowData: RowData[];
}

/** A single row of cells within `GridData`. */
export interface RowData {
    /** Cells in column order starting at `GridData.startColumn`. */
    values: CellData[];
}

/** Full data, formula, evaluated result, formatting, hyperlink, and note of one cell. */
export interface CellData {
    /** Value or formula as entered by the user. */
    userEnteredValue?: ExtendedValue;
    /** Evaluated value computed by Sheets (read-only). */
    effectiveValue?: ExtendedValue;
    /** Rendered display string as shown in the UI (read-only). */
    formattedValue?: string;
    /** Formatting explicitly set by the user. */
    userEnteredFormat?: CellFormat;
    /** Effective resolved formatting (read-only). */
    effectiveFormat?: CellFormat;
    /** Hyperlink attached to the cell, if any. */
    hyperlink?: string;
    /** Note attached to the cell, if any. */
    note?: string;
    /** Data validation rule attached to the cell, if any. */
    dataValidation?: DataValidationRule;
}

/** Typed cell value union supporting numbers, strings, booleans, formulas, and formula errors. */
export interface ExtendedValue {
    /** Numeric value when the cell holds a number. */
    numberValue?: number;
    /** String value when the cell holds text. */
    stringValue?: string;
    /** Boolean value when the cell holds `TRUE` or `FALSE`. */
    boolValue?: boolean;
    /** Formula string starting with `=` (present on `userEnteredValue`). */
    formulaValue?: string;
    /** Formula evaluation error (present on `effectiveValue` when a formula errors). */
    errorValue?: ErrorValue;
}

/** Formula evaluation error reported on `ExtendedValue.errorValue`. */
export interface ErrorValue {
    /** Sheets error kind (e.g. `"DIVIDE_BY_ZERO"`, `"REF"`, `"VALUE"`, `"NAME"`, `"N_A"`). */
    type: string;
    /** Human-readable diagnostic message from Sheets. */
    message: string;
}

/** Cell formatting (read view). */
export interface CellFormat {
    /** Number formatting pattern and category. */
    numberFormat?: NumberFormat;
    /** Cell fill color as `#RRGGBB`. */
    backgroundColor?: ColorHex;
    /** Cell borders. */
    borders?: Borders;
    /** Cell inner padding in pixels. */
    padding?: Padding;
    /** Horizontal alignment (`"LEFT"`, `"CENTER"`, `"RIGHT"`). */
    horizontalAlignment?: string;
    /** Vertical alignment (`"TOP"`, `"MIDDLE"`, `"BOTTOM"`). */
    verticalAlignment?: string;
    /** Text wrapping mode (`"OVERFLOW_CELL"`, `"CLIP"`, `"WRAP"`). */
    wrapStrategy?: string;
    /** Text style (font, size, weight, color, link). */
    textFormat?: TextFormat;
}

/** Number display format for a cell. */
export interface NumberFormat {
    /** Number format type (e.g. `"CURRENCY"`, `"PERCENT"`, `"DATE"`, `"NUMBER"`). */
    type: string;
    /** Custom Sheets format pattern (e.g. `"$#,##0.00"`, `"yyyy-mm-dd"`). */
    pattern?: string;
}

/** Cell border configuration on four sides. */
export interface Borders {
    /** Top border. */
    top?: Border;
    /** Bottom border. */
    bottom?: Border;
    /** Left border. */
    left?: Border;
    /** Right border. */
    right?: Border;
}

/** A single cell border line. */
export interface Border {
    /** Border line style (`"SOLID"`, `"DASHED"`, `"NONE"`, etc.). */
    style: BorderStyle;
    /** Border color as `#RRGGBB` (defaults to black when omitted). */
    color?: ColorHex;
}

/** Cell padding in pixels. */
export interface Padding {
    /** Top padding in pixels. */
    top?: number;
    /** Right padding in pixels. */
    right?: number;
    /** Bottom padding in pixels. */
    bottom?: number;
    /** Left padding in pixels. */
    left?: number;
}

/** Text style inside a cell (read view). */
export interface TextFormat {
    /** Text color as `#RRGGBB`. */
    foregroundColor?: ColorHex;
    /** Font family name (e.g. `"Arial"`, `"Roboto Mono"`). */
    fontFamily?: string;
    /** Font size in points. */
    fontSize?: number;
    /** Bold weight. */
    bold?: boolean;
    /** Italic style. */
    italic?: boolean;
    /** Strikethrough decoration. */
    strikethrough?: boolean;
    /** Underline decoration. */
    underline?: boolean;
    /** Link URL, if set on the text format. */
    linkUri?: string;
}

/** Condition value for validation, filtering, or conditional formatting. */
export interface ConditionValue {
    /** Literal comparison value (number, text, or formula string). */
    userEnteredValue?: string;
    /** Relative date keyword (e.g. `"TODAY"`, `"YESTERDAY"`, `"PAST_WEEK"`). */
    relativeDate?: string;
}

/** Boolean condition used by data validation and conditional format rules. */
export interface BooleanCondition {
    /** Condition operator (e.g. `"ONE_OF_LIST"`, `"NUMBER_GREATER"`, `"CUSTOM_FORMULA"`). */
    type: ConditionType;
    /** Condition operand values (0, 1, or 2 entries depending on `type`). */
    values?: readonly Readonly<ConditionValue>[];
}

/** Data validation rule attached to a cell or range. */
export interface DataValidationRule {
    /** Validation condition. */
    condition: BooleanCondition;
    /** Help text displayed to users editing the cell. */
    inputMessage?: string;
    /** True to reject invalid input; false to show a warning. */
    strict?: boolean;
    /** True to display an in-cell dropdown for `ONE_OF_LIST` / `ONE_OF_RANGE`. */
    showCustomUi?: boolean;
}

/** A named range defined in a spreadsheet. */
export interface NamedRange {
    /** Server-assigned unique named range ID. */
    namedRangeId: string;
    /** Human-readable name usable in formulas and A1 notation. */
    name: string;
    /** Grid coordinates covered by this named range. */
    range: GridRange;
}

/** Sort criterion on a column index. */
export interface SortSpec {
    /** Zero-based column index to sort by. */
    dimensionIndex: number;
    /** Sort order (`"ASCENDING"` or `"DESCENDING"`). */
    sortOrder?: SortOrder;
}

/** Filter criterion for one column in a basic filter or filter view. */
export interface FilterCriteria {
    /** Exact values to hide from the filtered view. */
    hiddenValues?: readonly string[];
    /** Optional boolean condition rows must satisfy to remain visible. */
    condition?: BooleanCondition;
}

/** Basic filter active on a worksheet. */
export interface BasicFilter {
    /** Range covered by the basic filter. */
    range: GridRange;
    /** Sort specifications applied by the filter. */
    sortSpecs?: readonly Readonly<SortSpec>[];
    /** Per-column filter criteria keyed by zero-based column index (as decimal string). */
    criteria?: Record<string, FilterCriteria>;
}

/** Saved named filter view on a worksheet. */
export interface FilterView {
    /** Server-assigned filter view ID. */
    filterViewId: number;
    /** Display name of the filter view. */
    title: string;
    /** Range covered by the filter view. */
    range: GridRange;
    /** Sort specifications applied by the filter view. */
    sortSpecs?: SortSpec[];
    /** Per-column filter criteria keyed by zero-based column index (as decimal string). */
    criteria?: Record<string, FilterCriteria>;
}

/** Conditional formatting rule applied to one or more ranges on a sheet. */
export interface ConditionalFormatRule {
    /** Ranges where the rule is evaluated. */
    ranges: GridRange[];
    /** Condition that triggers formatting (present on boolean rules). */
    booleanCondition?: BooleanCondition;
    /** Cell format applied when `booleanCondition` matches. */
    booleanFormat?: CellFormat;
}

/** Protected range restricting edits on a sheet or cell range. */
export interface ProtectedRange {
    /** Server-assigned protected range ID. */
    protectedRangeId: number;
    /** Protected cell range (or whole sheet when row/col bounds are omitted). */
    range: GridRange;
    /** Optional named range ID backing this protection. */
    namedRangeId?: string;
    /** Human-readable description of why the range is protected. */
    description?: string;
    /** True when edits show a warning rather than being blocked. */
    warningOnly: boolean;
    /** Email addresses of users allowed to edit the protected range. */
    editorUsers: string[];
    /** Email addresses of Google Groups allowed to edit the protected range. */
    editorGroups: string[];
}

/** Summary of an embedded chart on a worksheet. */
export interface EmbeddedChart {
    /** Server-assigned chart object ID (used by `updateChartSpec` and `deleteEmbeddedObject`). */
    chartId: number;
    /** Chart title, if set. */
    title: string;
    /** Chart kind (e.g. `"BAR"`, `"LINE"`, `"COLUMN"`, `"PIE"`). */
    chartType: string;
    /** Sheet ID where the chart is anchored, if anchored to a cell. */
    anchorSheetId?: number;
    /** Zero-based anchor row index, if anchored to a cell. */
    anchorRowIndex?: number;
    /** Zero-based anchor column index, if anchored to a cell. */
    anchorColumnIndex?: number;
}

/** Author of a comment post. */
export interface PostAuthor {
    /** Display name of the author; empty when anonymous. */
    displayName: string;
    /** Optional People API user resource name (`users/{user}`). */
    user?: string;
    /** True when the author is anonymous. */
    anonymous: boolean;
    /** True when the authenticated user authored this post. */
    me: boolean;
}

/** A single post (head post or reply) inside a spreadsheet comment thread. */
export interface CommentPost {
    /** Unique ID of this post. */
    postId: string;
    /** Plain-text body of the post. */
    content: string;
    /** HTML-rendered body of the post. */
    contentHtml: string;
    /** Author metadata. */
    author: PostAuthor;
    /** RFC 3339 creation timestamp. */
    createTime: string;
    /** RFC 3339 last update timestamp. */
    updateTime: string;
    /** True when the post has been deleted. */
    deleted: boolean;
    /** Thread state transition performed by this post, if any. */
    commentAction?: CommentAction;
    /** Email address newly assigned to the thread by this post, if any. */
    assigneeEmail?: string;
    /** True when the post came from an imported spreadsheet. */
    fromImportedSpreadsheet: boolean;
    /** True when the post came from a copied spreadsheet. */
    fromCopiedSpreadsheet: boolean;
}

/** Cell coordinate range bound to a `CommentThread` via `anchorId`. */
export interface CommentAnchor {
    /** Anchor ID referenced by `CommentThread.anchorId`. */
    anchorId: string;
    /** Coordinate range inside the sheet where this comment is anchored. */
    range: GridRange;
}

/** A native Google Sheets comment thread (anchored to a cell via `anchorId`). */
export interface CommentThread {
    /** Unique ID of this comment thread. */
    commentId: string;
    /** ID of the `CommentAnchor` on a sheet; empty if unanchored. */
    anchorId: string;
    /**
     * Resolved sheet, `GridRange`, and formatted A1 address (e.g. `"Deals!C2"`) for this comment's
     * anchor, populated automatically by `getSpreadsheet(..., { includeComments: true })` and
     * `batchUpdate(..., { includeSpreadsheetInResponse: true, commentsViewMode: "COMMENTS_VIEW_MODE_INCLUDED" })`
     * when anchored.
     */
    location?: CommentLocation;
    /** Plain-text snippet quoted from the cell when the comment was created. */
    plainTextQuote: string;
    /** Whether the thread is `"OPEN"` or `"RESOLVED"`. */
    status: CommentThreadStatus;
    /** First post in the thread. */
    headPost: CommentPost;
    /** Replies to `headPost`, in chronological order. */
    replies: CommentPost[];
}

// ---------------------------------------------------------------------------
// Values API types (`spreadsheets.values.*`)
// ---------------------------------------------------------------------------

/** A 2D block of values returned by `getValues` and `batchGetValues`. */
export interface ValueRange {
    /** Resolved A1 range covered by the returned values (e.g. `"Sheet1!A1:D10"`). */
    range: string;
    /** Whether `values` is indexed by `"ROWS"` or `"COLUMNS"`. */
    majorDimension: Dimension;
    /** 2D array of typed cell values (trailing empty cells/rows are omitted by Sheets). */
    values: CellValue[][];
}

/** One range entry for `batchUpdateValues`. */
export interface ValueRangeInput {
    /** Target range in A1 notation (e.g. `"Sheet1!A1:C3"`). */
    range: string;
    /** 2D array of values to write. */
    values: readonly (readonly CellValue[])[];
    /** Organization of `values` (`"ROWS"` default, or `"COLUMNS"`). */
    majorDimension?: Dimension;
}

/** Options for `getValues` and `batchGetValues`. */
export interface GetValuesOptions {
    /** How values are returned (`"FORMATTED_VALUE"` default, `"UNFORMATTED_VALUE"`, or `"FORMULA"`). */
    valueRenderOption?: ValueRenderOption;
    /** How dates/times are returned (`"FORMATTED_STRING"` or `"SERIAL_NUMBER"`). */
    dateTimeRenderOption?: DateTimeRenderOption;
    /** Return values grouped by `"ROWS"` (default) or `"COLUMNS"`. */
    majorDimension?: Dimension;
}

/** Options for `updateValues`. */
export interface UpdateValuesOptions {
    /** How inputs are parsed (default `"USER_ENTERED"` so numbers, dates, and `=FORMULAS` work). */
    valueInputOption?: ValueInputOption;
    /** Major dimension of `values` (default `"ROWS"`). */
    majorDimension?: Dimension;
    /** Include the updated `ValueRange` in the result (default `false`). */
    includeValuesInResponse?: boolean;
    /** Value render option when `includeValuesInResponse` is `true`. */
    responseValueRenderOption?: ValueRenderOption;
    /** Date/time render option when `includeValuesInResponse` is `true`. */
    responseDateTimeRenderOption?: DateTimeRenderOption;
}

/** Result returned by `updateValues`. */
export interface UpdateValuesResult {
    /** Spreadsheet ID that was updated. */
    spreadsheetId: string;
    /** A1 range that was updated. */
    updatedRange: string;
    /** Number of rows updated. */
    updatedRows: number;
    /** Number of columns updated. */
    updatedColumns: number;
    /** Total number of cells updated. */
    updatedCells: number;
    /** Updated cell values (present when `includeValuesInResponse: true`). */
    updatedData?: ValueRange;
}

/** Options for `batchUpdateValues`. */
export interface BatchUpdateValuesOptions {
    /** How inputs are parsed (default `"USER_ENTERED"`). */
    valueInputOption?: ValueInputOption;
    /** Include updated `ValueRange` payloads in each per-range response (default `false`). */
    includeValuesInResponse?: boolean;
    /** Value render option when `includeValuesInResponse` is `true`. */
    responseValueRenderOption?: ValueRenderOption;
    /** Date/time render option when `includeValuesInResponse` is `true`. */
    responseDateTimeRenderOption?: DateTimeRenderOption;
}

/** Result returned by `batchUpdateValues`. */
export interface BatchUpdateValuesResult {
    /** Spreadsheet ID that was updated. */
    spreadsheetId: string;
    /** Total rows updated across all ranges. */
    totalUpdatedRows: number;
    /** Total columns updated across all ranges. */
    totalUpdatedColumns: number;
    /** Total cells updated across all ranges. */
    totalUpdatedCells: number;
    /** Number of distinct sheets updated. */
    totalUpdatedSheets: number;
    /** Per-range update summaries in request order. */
    responses: UpdateValuesResult[];
}

/** Options for `appendValues`. */
export interface AppendValuesOptions {
    /** How inputs are parsed (default `"USER_ENTERED"`). */
    valueInputOption?: ValueInputOption;
    /** How new rows are placed (default `"INSERT_ROWS"`, or `"OVERWRITE"`). */
    insertDataOption?: InsertDataOption;
    /** Major dimension of `values` (default `"ROWS"`). */
    majorDimension?: Dimension;
    /** Include the written `ValueRange` in the result (default `false`). */
    includeValuesInResponse?: boolean;
    /** Value render option when `includeValuesInResponse` is `true`. */
    responseValueRenderOption?: ValueRenderOption;
    /** Date/time render option when `includeValuesInResponse` is `true`. */
    responseDateTimeRenderOption?: DateTimeRenderOption;
}

/** Result returned by `appendValues`. */
export interface AppendValuesResult {
    /** Spreadsheet ID that was updated. */
    spreadsheetId: string;
    /** A1 range of the table that values were appended to. */
    tableRange: string;
    /** Details of the exact range and cell count written. */
    updates: UpdateValuesResult;
}

/** Result returned by `clearValues`. */
export interface ClearValuesResult {
    /** Spreadsheet ID that was cleared. */
    spreadsheetId: string;
    /** A1 range whose values were cleared. */
    clearedRange: string;
}

/** Result returned by `batchClearValues`. */
export interface BatchClearValuesResult {
    /** Spreadsheet ID that was cleared. */
    spreadsheetId: string;
    /** A1 ranges whose values were cleared. */
    clearedRanges: string[];
}

// ---------------------------------------------------------------------------
// Spreadsheet lifecycle options
// ---------------------------------------------------------------------------

/** Options for `getSpreadsheet`. */
export interface GetSpreadsheetOptions {
    /** Include full cell/grid data (default `false` for fast metadata-only reads). */
    includeGridData?: boolean;
    /** Restrict returned grid data to these A1 ranges (implies scoped data when `includeGridData: true`). */
    ranges?: readonly string[];
    /** How comment threads and cell anchors are returned (default `COMMENTS_VIEW_MODE_OMITTED`). */
    commentsViewMode?: CommentsViewMode;
    /** Shorthand for `commentsViewMode: "COMMENTS_VIEW_MODE_INCLUDED"`. */
    includeComments?: boolean;
}

/** Options for `addComment`. */
export interface AddCommentOptions {
    /** Optional email address to assign this comment thread to (at most 2048 UTF-8 bytes). */
    assigneeEmailAddress?: string;
}

/** Input for `replyToComment`. */
export interface ReplyToCommentInput {
    /** Reply plain-text body (required unless `commentAction` is `"RESOLVE"` or `"REOPEN"`; at most 2048 UTF-8 bytes). */
    content?: string;
    /** Optional thread state transition (`"RESOLVE"` or `"REOPEN"`). */
    commentAction?: CommentAction;
    /** Optional email address to reassign the comment thread to (only for assigned threads; cannot be combined with `commentAction`). */
    assigneeEmail?: string;
}

/** Specification for one worksheet tab created by `createSpreadsheet`. */
export interface InitialSheetSpec {
    /** Tab title. */
    title: string;
    /** Optional header row written to row 1 (styled bold with light header fill by default). */
    headers?: readonly string[];
    /** Optional data rows written starting at row 2 (or row 1 when `headers` is omitted). */
    rows?: readonly (readonly CellValue[])[];
    /** Freeze row 1 when `headers` is provided (default `true`). */
    freezeHeaderRow?: boolean;
    /** Custom header row background hex color (default `"#f1f3f4"` when `headers` is provided). */
    headerBackground?: ColorHex;
    /** Auto-resize populated columns to fit content (default `false`). */
    autoResizeColumns?: boolean;
    /** Optional tab highlight color as `#RRGGBB`. */
    tabColor?: ColorHex;
    /** How `rows` values are parsed (default `"USER_ENTERED"`). */
    valueInputOption?: ValueInputOption;
}

/** Options for `createSpreadsheet`. */
export interface CreateSpreadsheetOptions {
    /** Optional locale (e.g. `"en_US"`). */
    locale?: string;
    /** Optional IANA time zone (e.g. `"America/New_York"`). */
    timeZone?: string;
    /** Optional initial tabs with optional headers, rows, header styling, and freeze settings. */
    sheets?: readonly Readonly<InitialSheetSpec>[];
}

// ---------------------------------------------------------------------------
// Style & property patches (automatic `fields` mask; `null` clears)
// ---------------------------------------------------------------------------

/** Patch for cell text formatting. Pass `null` on clearable properties to reset them. */
export interface TextFormatPatch {
    /** Text color as `#RRGGBB`, or `null` to clear to default. */
    foregroundColor?: ColorHex | null;
    /** Font family name (e.g. `"Arial"`, `"Roboto Mono"`), or `null` to clear. */
    fontFamily?: string | null;
    /** Font size in points, or `null` to clear. */
    fontSize?: number | null;
    /** Bold weight. */
    bold?: boolean;
    /** Italic style. */
    italic?: boolean;
    /** Strikethrough decoration. */
    strikethrough?: boolean;
    /** Underline decoration. */
    underline?: boolean;
    /** Link URL, or `null` to remove link. */
    linkUri?: string | null;
}

/** Patch for cell formatting. Automatic Google `fields` mask; pass `null` to clear. */
export interface CellFormatPatch {
    /** Number format `{ type, pattern? }`, or `null` to reset to automatic. */
    numberFormat?: { type: NumberFormatType; pattern?: string } | null;
    /** Cell fill color as `#RRGGBB`, or `null` to clear fill. */
    backgroundColor?: ColorHex | null;
    /** Borders (`top`, `bottom`, `left`, `right`), or `null` to clear all four borders. */
    borders?: Borders | null;
    /** Inner cell padding in pixels, or `null` to reset. */
    padding?: Padding | null;
    /** Horizontal alignment, or `null` to reset. */
    horizontalAlignment?: HorizontalAlign | null;
    /** Vertical alignment, or `null` to reset. */
    verticalAlignment?: VerticalAlign | null;
    /** Text wrap strategy, or `null` to reset. */
    wrapStrategy?: WrapStrategy | null;
    /** Text style properties to update. */
    textFormat?: TextFormatPatch;
}

/** Input cell payload for `updateCells` and `appendCells`. */
export interface CellInput {
    /** Literal scalar value (`string`, `number`, `boolean`, or `null` to clear). Always written literally; use `formula` for `=...` formulas. Mutually exclusive with `formula`. */
    value?: CellValue;
    /** Explicit formula string (e.g. `"=SUM(A2:A10)"`). Mutually exclusive with `value`. */
    formula?: string;
    /** Cell formatting patch to apply to this cell. */
    format?: CellFormatPatch;
    /** Cell note text, or `null` to clear an existing note. */
    note?: string | null;
    /** Data validation rule, or `null` to clear validation. */
    dataValidation?: DataValidationRule | null;
}

/** Patch for `updateSpreadsheetProperties`. */
export interface SpreadsheetPropertiesPatch {
    /** New spreadsheet title. */
    title?: string;
    /** New locale identifier (e.g. `"en_US"`). */
    locale?: string;
    /** New recalculation interval. */
    autoRecalc?: RecalculationInterval;
    /** New IANA time zone (e.g. `"UTC"`). */
    timeZone?: string;
}

/** Patch for `updateSheetProperties`. */
export interface SheetPropertiesPatch {
    /** New tab title. */
    title?: string;
    /** New zero-based tab position. */
    index?: number;
    /** Hide or unhide the tab. */
    hidden?: boolean;
    /** Tab highlight color as `#RRGGBB`, or `null` to clear. */
    tabColor?: ColorHex | null;
    /** Toggle right-to-left sheet layout. */
    rightToLeft?: boolean;
    /** New total row count. */
    rowCount?: number;
    /** New total column count. */
    columnCount?: number;
    /** Number of frozen top rows (`0` unfreezes). */
    frozenRowCount?: number;
    /** Number of frozen left columns (`0` unfreezes). */
    frozenColumnCount?: number;
    /** Hide or show gridlines. */
    hideGridlines?: boolean;
}

/** Patch for `updateDimensionProperties`. */
export interface DimensionPropertiesPatch {
    /** Column width or row height in pixels. */
    pixelSize?: number;
    /** Hide or unhide the rows/columns. */
    hiddenByUser?: boolean;
}

/** Overlaid chart position anchored to a cell on a worksheet. */
export interface ChartPositionInput {
    /** Anchor sheet ID for an overlaid chart. */
    sheetId: number;
    /** Zero-based anchor row index (default `0`). */
    rowIndex?: number;
    /** Zero-based anchor column index (default `0`). */
    columnIndex?: number;
    /** Horizontal pixel offset from anchor cell (default `0`). */
    offsetXPixels?: number;
    /** Vertical pixel offset from anchor cell (default `0`). */
    offsetYPixels?: number;
    /** Chart width in pixels (default `600`). */
    widthPixels?: number;
    /** Chart height in pixels (default `371`). */
    heightPixels?: number;
}

/** Specification for creating or updating a basic chart (`BAR`, `LINE`, `COLUMN`, `AREA`, `SCATTER`, etc.). */
export interface BasicChartSpecInput {
    /** Chart title. */
    title?: string;
    /** Chart subtitle. */
    subtitle?: string;
    /** Chart visualization type. */
    chartType: BasicChartType;
    /** Legend position (default `"BOTTOM_LEGEND"`). */
    legendPosition?: ChartLegendPosition;
    /** Stacking mode (`"NOT_STACKED"`, `"STACKED"`, `"PERCENT_STACKED"`). */
    stackedType?: ChartStackedType;
    /** Domain (X-axis / category labels) source range. */
    domainRange: GridRange;
    /** One or more series (Y-axis value) source ranges. */
    seriesRanges: readonly Readonly<GridRange>[];
    /** Number of header rows/columns in the source ranges (default `1`). */
    headerCount?: number;
}

// ---------------------------------------------------------------------------
// Strongly-typed `SheetUpdate` discriminated union (`spreadsheets.batchUpdate`)
// ---------------------------------------------------------------------------

/** Update spreadsheet-level title, locale, timeZone, or autoRecalc. */
export interface UpdateSpreadsheetPropertiesUpdate {
    /** Discriminator. */
    kind: "updateSpreadsheetProperties";
    /** Properties to update. */
    properties: SpreadsheetPropertiesPatch;
}

/** Add a new worksheet tab. */
export interface AddSheetUpdate {
    /** Discriminator. */
    kind: "addSheet";
    /** Tab title. */
    title: string;
    /** Optional zero-based tab index. */
    index?: number;
    /** Optional numeric sheet ID (server assigns one when omitted). */
    sheetId?: number;
    /** Optional initial row count. */
    rowCount?: number;
    /** Optional initial column count. */
    columnCount?: number;
    /** Optional frozen row count. */
    frozenRowCount?: number;
    /** Optional frozen column count. */
    frozenColumnCount?: number;
    /** Optional tab highlight color as `#RRGGBB`. */
    tabColor?: ColorHex;
    /** True to create the tab hidden. */
    hidden?: boolean;
    /** True for right-to-left layout. */
    rightToLeft?: boolean;
}

/** Delete a worksheet tab by its numeric `sheetId`. */
export interface DeleteSheetUpdate {
    /** Discriminator. */
    kind: "deleteSheet";
    /** Numeric sheet ID to delete. */
    sheetId: number;
}

/** Duplicate an existing worksheet tab. */
export interface DuplicateSheetUpdate {
    /** Discriminator. */
    kind: "duplicateSheet";
    /** Numeric sheet ID of the source tab to copy. */
    sourceSheetId: number;
    /** Optional zero-based position for the copy. */
    insertSheetIndex?: number;
    /** Optional title for the duplicated tab. */
    newSheetName?: string;
    /** Optional numeric sheet ID for the copy. */
    newSheetId?: number;
}

/** Update properties of an existing worksheet tab (rename, freeze, tabColor, grid size, hide). */
export interface UpdateSheetPropertiesUpdate {
    /** Discriminator. */
    kind: "updateSheetProperties";
    /** Target numeric sheet ID. */
    sheetId: number;
    /** Properties to update (fields mask computed automatically). */
    properties: SheetPropertiesPatch;
}

/** Apply uniform formatting, value, note, or validation across a `GridRange`. */
export interface RepeatCellUpdate {
    /** Discriminator. */
    kind: "repeatCell";
    /** Target cell range. */
    range: GridRange;
    /** Cell attributes to repeat across `range` (fields mask computed automatically). */
    cell: CellInput;
}

/** Write structured `CellInput` rows (values, formulas, formatting, notes) starting at a coordinate or range. */
export interface UpdateCellsUpdate {
    /** Discriminator. */
    kind: "updateCells";
    /** Starting top-left cell (mutually exclusive with `range`). */
    start?: GridCoordinate;
    /** Explicit target range (mutually exclusive with `start`). */
    range?: GridRange;
    /** 2D array of `CellInput` cells to write (rows of cells). */
    rows: readonly (readonly Readonly<CellInput>[])[];
}

/** Append structured `CellInput` rows (with formatting/formulas/notes) to the end of a sheet. */
export interface AppendCellsUpdate {
    /** Discriminator. */
    kind: "appendCells";
    /** Target numeric sheet ID. */
    sheetId: number;
    /** Rows of `CellInput` cells to append. */
    rows: readonly (readonly Readonly<CellInput>[])[];
}

/** Update outer and inner borders across a `GridRange`. */
export interface UpdateBordersUpdate {
    /** Discriminator. */
    kind: "updateBorders";
    /** Target cell range. */
    range: GridRange;
    /** Outer top border (`style: "NONE"` clears). */
    top?: Border;
    /** Outer bottom border. */
    bottom?: Border;
    /** Outer left border. */
    left?: Border;
    /** Outer right border. */
    right?: Border;
    /** Inner horizontal borders between rows. */
    innerHorizontal?: Border;
    /** Inner vertical borders between columns. */
    innerVertical?: Border;
}

/** Merge cells in a `GridRange`. */
export interface MergeCellsUpdate {
    /** Discriminator. */
    kind: "mergeCells";
    /** Range to merge. */
    range: GridRange;
    /** Merge mode (default `"MERGE_ALL"`). */
    mergeType?: MergeType;
}

/** Unmerge any merged cells intersecting a `GridRange`. */
export interface UnmergeCellsUpdate {
    /** Discriminator. */
    kind: "unmergeCells";
    /** Range to unmerge. */
    range: GridRange;
}

/** Copy data and/or formatting from `source` to `destination`. */
export interface CopyPasteUpdate {
    /** Discriminator. */
    kind: "copyPaste";
    /** Source range to copy from. */
    source: GridRange;
    /** Destination range to paste into. */
    destination: GridRange;
    /** What to paste (default `"PASTE_NORMAL"`). */
    pasteType?: PasteType;
    /** Orientation transform (default `"NORMAL"`). */
    pasteOrientation?: PasteOrientation;
}

/** Cut cells from `source` and paste starting at `destination`. */
export interface CutPasteUpdate {
    /** Discriminator. */
    kind: "cutPaste";
    /** Source range to cut. */
    source: GridRange;
    /** Top-left destination coordinate. */
    destination: GridCoordinate;
    /** What to paste (default `"PASTE_NORMAL"`). */
    pasteType?: PasteType;
}

/** Auto-fill formulas or patterns across a range. */
export interface AutoFillUpdate {
    /** Discriminator. */
    kind: "autoFill";
    /** Range to auto-fill (mutually exclusive with `sourceAndDestination`). */
    range?: GridRange;
    /** Explicit source range + fill direction/length (mutually exclusive with `range`). */
    sourceAndDestination?: {
        /** Source cells containing the pattern/formula. */
        source: GridRange;
        /** Fill direction (`"ROWS"` or `"COLUMNS"`). */
        dimension: Dimension;
        /** Number of rows/columns to fill (positive = down/right, negative = up/left). */
        fillLength: number;
    };
    /** Use alternate series expansion when available (default `false`). */
    useAlternateSeries?: boolean;
}

/** Paste delimited text (CSV/TSV) or HTML starting at `coordinate`. */
export interface PasteDataUpdate {
    /** Discriminator. */
    kind: "pasteData";
    /** Top-left destination cell. */
    coordinate: GridCoordinate;
    /** Text or HTML payload to paste. */
    data: string;
    /** What to paste (default `"PASTE_NORMAL"`). */
    type?: PasteType;
    /** Delimiter string (e.g. `","` or `"\t"`). Mutually exclusive with `html: true`. */
    delimiter?: string;
    /** Set `true` when `data` is HTML. */
    html?: boolean;
}

/** Find and replace text across the spreadsheet, one sheet, or a specific `GridRange`. */
export interface FindReplaceUpdate {
    /** Discriminator. */
    kind: "findReplace";
    /** Text or regex pattern to find. */
    find: string;
    /** Replacement text. */
    replacement: string;
    /** Case-sensitive match (default `false`). */
    matchCase?: boolean;
    /** Match the entire cell content only (default `false`). */
    matchEntireCell?: boolean;
    /** Treat `find` as a RE2 regular expression (default `false`). */
    searchByRegex?: boolean;
    /** Also search inside formulas (default `false`). */
    includeFormulas?: boolean;
    /** Search a specific range (mutually exclusive with `sheetId` and `allSheets`). */
    range?: GridRange;
    /** Search one sheet by ID (mutually exclusive with `range` and `allSheets`). */
    sheetId?: number;
    /** Search all sheets (mutually exclusive with `range` and `sheetId`; default `true` when neither is set). */
    allSheets?: boolean;
}

/** Insert empty rows or columns at `range`. */
export interface InsertDimensionUpdate {
    /** Discriminator. */
    kind: "insertDimension";
    /** Row or column slice to insert. */
    range: DimensionRange;
    /** Inherit formatting from the preceding row/column instead of the following one (default `false`). */
    inheritFromBefore?: boolean;
}

/** Delete rows or columns at `range`. */
export interface DeleteDimensionUpdate {
    /** Discriminator. */
    kind: "deleteDimension";
    /** Row or column slice to delete. */
    range: DimensionRange;
}

/** Append empty rows or columns at the end of a sheet. */
export interface AppendDimensionUpdate {
    /** Discriminator. */
    kind: "appendDimension";
    /** Target numeric sheet ID. */
    sheetId: number;
    /** Whether to append `"ROWS"` or `"COLUMNS"`. */
    dimension: Dimension;
    /** Number of rows or columns to append. */
    length: number;
}

/** Move rows or columns to a new zero-based `destinationIndex`. */
export interface MoveDimensionUpdate {
    /** Discriminator. */
    kind: "moveDimension";
    /** Source row or column slice to move. */
    source: DimensionRange;
    /** Zero-based destination index before the move. */
    destinationIndex: number;
}

/** Resize or hide/unhide rows or columns. */
export interface UpdateDimensionPropertiesUpdate {
    /** Discriminator. */
    kind: "updateDimensionProperties";
    /** Row or column slice to update. */
    range: DimensionRange;
    /** Pixel size and/or visibility properties (fields mask computed automatically). */
    properties: DimensionPropertiesPatch;
}

/** Auto-fit row heights or column widths to their content. */
export interface AutoResizeDimensionsUpdate {
    /** Discriminator. */
    kind: "autoResizeDimensions";
    /** Row or column slice to auto-resize. */
    dimensions: DimensionRange;
}

/** Insert empty cells at `range`, shifting existing cells down (`"ROWS"`) or right (`"COLUMNS"`). */
export interface InsertRangeUpdate {
    /** Discriminator. */
    kind: "insertRange";
    /** Target range to insert. */
    range: GridRange;
    /** Direction to shift existing cells (`"ROWS"` or `"COLUMNS"`). */
    shiftDimension: Dimension;
}

/** Delete cells at `range`, shifting remaining cells up (`"ROWS"`) or left (`"COLUMNS"`). */
export interface DeleteRangeUpdate {
    /** Discriminator. */
    kind: "deleteRange";
    /** Target range to delete. */
    range: GridRange;
    /** Direction to shift remaining cells (`"ROWS"` or `"COLUMNS"`). */
    shiftDimension: Dimension;
}

/** Sort rows inside `range` by one or more columns. */
export interface SortRangeUpdate {
    /** Discriminator. */
    kind: "sortRange";
    /** Range to sort (exclude header row via `startRowIndex: 1` when headers exist). */
    range: GridRange;
    /** Ordered sort specifications (primary sort key first). */
    sortSpecs: readonly Readonly<SortSpec>[];
}

/** Set or replace the basic filter on a sheet. */
export interface SetBasicFilterUpdate {
    /** Discriminator. */
    kind: "setBasicFilter";
    /** Basic filter configuration. */
    filter: BasicFilter;
}

/** Remove the basic filter from a sheet. */
export interface ClearBasicFilterUpdate {
    /** Discriminator. */
    kind: "clearBasicFilter";
    /** Target numeric sheet ID. */
    sheetId: number;
}

/** Create a named filter view on a sheet. */
export interface AddFilterViewUpdate {
    /** Discriminator. */
    kind: "addFilterView";
    /** Display name of the new filter view. */
    title: string;
    /** Range covered by the filter view. */
    range: GridRange;
    /** Optional sort specs. */
    sortSpecs?: readonly Readonly<SortSpec>[];
    /** Optional per-column filter criteria. */
    criteria?: Record<string, FilterCriteria>;
}

/** Delete a filter view by ID. */
export interface DeleteFilterViewUpdate {
    /** Discriminator. */
    kind: "deleteFilterView";
    /** Filter view ID to delete. */
    filterId: number;
}

/** Set or clear (`rule: null`) a data validation rule across a `GridRange`. */
export interface SetDataValidationUpdate {
    /** Discriminator. */
    kind: "setDataValidation";
    /** Target cell range. */
    range: GridRange;
    /** Validation rule to set, or `null` to remove validation. */
    rule: DataValidationRule | null;
}

/** Trim leading, trailing, and repeated whitespace across cells in `range`. */
export interface TrimWhitespaceUpdate {
    /** Discriminator. */
    kind: "trimWhitespace";
    /** Target range. */
    range: GridRange;
}

/** Remove duplicate rows inside `range`. */
export interface DeleteDuplicatesUpdate {
    /** Discriminator. */
    kind: "deleteDuplicates";
    /** Range to deduplicate. */
    range: GridRange;
    /** Optional specific columns to compare (defaults to all columns in `range`). */
    comparisonColumns?: readonly Readonly<DimensionRange>[];
}

/** Split single-column delimited text into multiple columns. */
export interface TextToColumnsUpdate {
    /** Discriminator. */
    kind: "textToColumns";
    /** Single-column source range to split. */
    source: GridRange;
    /** Delimiter strategy (default `"AUTODETECT"`). */
    delimiterType?: DelimiterType;
    /** Custom delimiter string (required when `delimiterType === "CUSTOM"`). */
    delimiter?: string;
}

/** Create a named range. */
export interface AddNamedRangeUpdate {
    /** Discriminator. */
    kind: "addNamedRange";
    /** Name for the range (usable in formulas and A1 notation). */
    name: string;
    /** Grid coordinates covered by the named range. */
    range: GridRange;
    /** Optional explicit named range ID. */
    namedRangeId?: string;
}

/** Update an existing named range's name and/or coordinates. */
export interface UpdateNamedRangeUpdate {
    /** Discriminator. */
    kind: "updateNamedRange";
    /** Existing named range ID. */
    namedRangeId: string;
    /** Optional new name. */
    name?: string;
    /** Optional new range coordinates. */
    range?: GridRange;
}

/** Delete a named range by ID. */
export interface DeleteNamedRangeUpdate {
    /** Discriminator. */
    kind: "deleteNamedRange";
    /** Named range ID to delete. */
    namedRangeId: string;
}

/** Add a boolean conditional formatting rule at `index` (0 = highest priority). */
export interface AddConditionalFormatRuleUpdate {
    /** Discriminator. */
    kind: "addConditionalFormatRule";
    /** Ranges where the rule applies. */
    ranges: readonly Readonly<GridRange>[];
    /** Condition that triggers the format. */
    condition: BooleanCondition;
    /** Cell format applied when `condition` evaluates true. */
    format: CellFormatPatch;
    /** Zero-based rule priority index (default `0`). */
    index?: number;
}

/** Replace or move an existing conditional formatting rule by `index` (`rule` and `newIndex` are mutually exclusive). */
export interface UpdateConditionalFormatRuleUpdate {
    /** Discriminator. */
    kind: "updateConditionalFormatRule";
    /** Target numeric sheet ID (sent on the wire when moving via `newIndex`). */
    sheetId: number;
    /** Current zero-based index of the rule. */
    index: number;
    /** Replacement rule definition (mutually exclusive with `newIndex`). */
    rule?: {
        /** Ranges where the rule applies. */
        ranges: readonly Readonly<GridRange>[];
        /** Condition that triggers the format. */
        condition: BooleanCondition;
        /** Cell format applied when `condition` evaluates true. */
        format: CellFormatPatch;
    };
    /** New zero-based index to move the rule to (mutually exclusive with `rule`). */
    newIndex?: number;
}

/** Delete a conditional formatting rule at `index` on `sheetId`. */
export interface DeleteConditionalFormatRuleUpdate {
    /** Discriminator. */
    kind: "deleteConditionalFormatRule";
    /** Target numeric sheet ID. */
    sheetId: number;
    /** Zero-based index of the rule to delete. */
    index: number;
}

/** Protect a cell range or entire sheet. */
export interface AddProtectedRangeUpdate {
    /** Discriminator. */
    kind: "addProtectedRange";
    /** Range to protect (mutually exclusive with `namedRangeId`). */
    range?: GridRange;
    /** Named range ID to protect (mutually exclusive with `range`). */
    namedRangeId?: string;
    /** Optional explanation shown for this protected range. */
    description?: string;
    /** Show warning instead of blocking edits (default `false`). */
    warningOnly?: boolean;
    /** Users allowed to edit when `warningOnly` is `false`. */
    editorUsers?: readonly string[];
    /** Groups allowed to edit when `warningOnly` is `false`. */
    editorGroups?: readonly string[];
}

/** Update an existing protected range's description, bounds, or editors. */
export interface UpdateProtectedRangeUpdate {
    /** Discriminator. */
    kind: "updateProtectedRange";
    /** Existing protected range ID. */
    protectedRangeId: number;
    /** Optional updated range. */
    range?: GridRange;
    /** Optional updated description. */
    description?: string;
    /** Optional updated warning-only toggle. */
    warningOnly?: boolean;
    /** Optional replacement list of editor emails. */
    editorUsers?: readonly string[];
    /** Optional replacement list of editor group emails. */
    editorGroups?: readonly string[];
}

/** Delete a protected range by ID. */
export interface DeleteProtectedRangeUpdate {
    /** Discriminator. */
    kind: "deleteProtectedRange";
    /** Protected range ID to delete. */
    protectedRangeId: number;
}

/** Add an embedded basic chart to a sheet. */
export interface AddChartUpdate {
    /** Discriminator. */
    kind: "addChart";
    /** Chart specification (type, title, domain, series). */
    spec: BasicChartSpecInput;
    /** Position and size of the chart on a sheet. */
    position: ChartPositionInput;
}

/** Update an existing embedded chart's specification. */
export interface UpdateChartSpecUpdate {
    /** Discriminator. */
    kind: "updateChartSpec";
    /** Existing chart ID (from `EmbeddedChart.chartId` or `addChart` reply). */
    chartId: number;
    /** Replacement chart specification. */
    spec: BasicChartSpecInput;
}

/** Delete an embedded chart or slicer by its object ID. */
export interface DeleteEmbeddedObjectUpdate {
    /** Discriminator. */
    kind: "deleteEmbeddedObject";
    /** Embedded object ID (`chartId` / `slicerId`). */
    objectId: number;
}

/** Insert a native cell-anchored comment thread on a worksheet cell. */
export interface InsertCommentUpdate {
    /** Discriminator. */
    kind: "insertComment";
    /** Cell coordinate (`{ sheetId, rowIndex, columnIndex }`) to anchor this comment to. */
    coordinate: GridCoordinate;
    /** Plain-text comment body (non-empty, at most 2048 UTF-8 bytes). */
    content: string;
    /** Optional email address to assign this comment thread to (at most 2048 UTF-8 bytes). */
    assigneeEmailAddress?: string;
}

/** Add a reply post to an existing comment thread (optionally resolving, reopening, or reassigning). */
export interface AddCommentReplyUpdate {
    /** Discriminator. */
    kind: "addCommentReply";
    /** Target comment thread ID (`CommentThread.commentId`). */
    commentId: string;
    /** Reply plain-text body (required unless `commentAction` is `"RESOLVE"` or `"REOPEN"`; at most 2048 UTF-8 bytes). */
    content?: string;
    /** Optional thread state transition (`"RESOLVE"` or `"REOPEN"`). */
    commentAction?: CommentAction;
    /** Optional email address to reassign the comment thread to (only for assigned threads; cannot be combined with `commentAction`). */
    assigneeEmail?: string;
}

/** Update the text content of an existing comment post authored by the caller. */
export interface UpdateCommentPostUpdate {
    /** Discriminator. */
    kind: "updateCommentPost";
    /** Target comment thread ID (`CommentThread.commentId`). */
    commentId: string;
    /** ID of the post to update (`CommentPost.postId`). */
    postId: string;
    /** Replacement plain-text content (non-empty, at most 2048 UTF-8 bytes). */
    content: string;
}

/** Delete an entire comment thread authored by the caller. */
export interface DeleteCommentUpdate {
    /** Discriminator. */
    kind: "deleteComment";
    /** ID of the comment thread to delete. */
    commentId: string;
}

/** Delete a reply post authored by the caller from a comment thread. */
export interface DeleteCommentReplyUpdate {
    /** Discriminator. */
    kind: "deleteCommentReply";
    /** Target comment thread ID (`CommentThread.commentId`). */
    commentId: string;
    /** ID of the reply post to delete. */
    postId: string;
}

/** Discriminated union of all strongly-typed structural, formatting, and comment mutations for `batchUpdate`. */
export type SheetUpdate =
    | UpdateSpreadsheetPropertiesUpdate
    | AddSheetUpdate
    | DeleteSheetUpdate
    | DuplicateSheetUpdate
    | UpdateSheetPropertiesUpdate
    | RepeatCellUpdate
    | UpdateCellsUpdate
    | AppendCellsUpdate
    | UpdateBordersUpdate
    | MergeCellsUpdate
    | UnmergeCellsUpdate
    | CopyPasteUpdate
    | CutPasteUpdate
    | AutoFillUpdate
    | PasteDataUpdate
    | FindReplaceUpdate
    | InsertDimensionUpdate
    | DeleteDimensionUpdate
    | AppendDimensionUpdate
    | MoveDimensionUpdate
    | UpdateDimensionPropertiesUpdate
    | AutoResizeDimensionsUpdate
    | InsertRangeUpdate
    | DeleteRangeUpdate
    | SortRangeUpdate
    | SetBasicFilterUpdate
    | ClearBasicFilterUpdate
    | AddFilterViewUpdate
    | DeleteFilterViewUpdate
    | SetDataValidationUpdate
    | TrimWhitespaceUpdate
    | DeleteDuplicatesUpdate
    | TextToColumnsUpdate
    | AddNamedRangeUpdate
    | UpdateNamedRangeUpdate
    | DeleteNamedRangeUpdate
    | AddConditionalFormatRuleUpdate
    | UpdateConditionalFormatRuleUpdate
    | DeleteConditionalFormatRuleUpdate
    | AddProtectedRangeUpdate
    | UpdateProtectedRangeUpdate
    | DeleteProtectedRangeUpdate
    | AddChartUpdate
    | UpdateChartSpecUpdate
    | DeleteEmbeddedObjectUpdate
    | InsertCommentUpdate
    | AddCommentReplyUpdate
    | UpdateCommentPostUpdate
    | DeleteCommentUpdate
    | DeleteCommentReplyUpdate;

/** Options for `batchUpdate`. */
export interface BatchUpdateOptions {
    /** Return the updated `Spreadsheet` in `BatchUpdateResult.updatedSpreadsheet` (default `false`). */
    includeSpreadsheetInResponse?: boolean;
    /** Optional A1 ranges to include when `includeSpreadsheetInResponse: true`. */
    responseRanges?: readonly string[];
    /** Include grid cell data when `includeSpreadsheetInResponse: true` (default `false`). */
    responseIncludeGridData?: boolean;
    /** Comments view mode applied to `updatedSpreadsheet` when `includeSpreadsheetInResponse: true`. */
    commentsViewMode?: CommentsViewMode;
}

/** Typed per-update reply returned by `batchUpdate`. */
export type UpdateReply =
    | { /** Reply kind. */ kind: "addSheet"; /** Properties of the created tab. */ properties: SheetProperties }
    | { /** Reply kind. */ kind: "duplicateSheet"; /** Properties of the duplicated tab. */ properties: SheetProperties }
    | { /** Reply kind. */ kind: "addNamedRange"; /** Created named range. */ namedRange: NamedRange }
    | { /** Reply kind. */ kind: "addFilterView"; /** Created filter view. */ filter: FilterView }
    | { /** Reply kind. */ kind: "addProtectedRange"; /** Created protected range. */ protectedRange: ProtectedRange }
    | { /** Reply kind. */ kind: "addChart"; /** Created embedded chart summary. */ chart: EmbeddedChart }
    | {
        /** Reply kind. */
        kind: "findReplace";
        /** Number of value cells changed. */
        valuesChanged: number;
        /** Number of formula cells changed. */
        formulasChanged: number;
        /** Number of rows modified. */
        rowsChanged: number;
        /** Number of sheets modified. */
        sheetsChanged: number;
        /** Total occurrences replaced. */
        occurrencesChanged: number;
    }
    | { /** Reply kind. */ kind: "deleteDuplicates"; /** Number of duplicate rows removed. */ duplicatesRemovedCount: number }
    | { /** Reply kind. */ kind: "trimWhitespace"; /** Number of cells modified. */ cellsChangedCount: number }
    | { /** Reply kind. */ kind: "insertComment"; /** Newly created comment thread. */ commentThread: CommentThread }
    | { /** Reply kind. */ kind: "addCommentReply"; /** Newly created reply post. */ post: CommentPost }
    | { /** Reply kind. */ kind: "empty" };

/** Result returned by `batchUpdate`. */
export interface BatchUpdateResult {
    /** Spreadsheet ID that was mutated. */
    spreadsheetId: string;
    /** One typed `UpdateReply` per update in request order. */
    replies: UpdateReply[];
    /** Updated `Spreadsheet` snapshot (present when `includeSpreadsheetInResponse: true`). */
    updatedSpreadsheet?: Spreadsheet;
    /** Status of comment updates applied in the batch, if reported by the API. */
    commentUpdateState?: CommentUpdateState;
}

// ---------------------------------------------------------------------------
// Pure in-memory helper types
// ---------------------------------------------------------------------------

/** Options for `toRecords`. */
export interface ToRecordsOptions {
    /** Zero-based row index containing column headers (default `0`). */
    headerRowIndex?: number;
    /** Skip rows where every cell is `null` or empty string (default `true`). */
    skipEmptyRows?: boolean;
    /** Trim whitespace around header names (default `true`). */
    trimHeaders?: boolean;
}

/** Options for `toMarkdown`. */
export interface ToMarkdownOptions {
    /** Treat row 0 as the Markdown table header row (default `true`). */
    hasHeader?: boolean;
}

/** Options for `findCells`. */
export interface FindCellsOptions {
    /** Optional sheet title used to format `a1` addresses (e.g. `"Sales!B4"`). */
    sheetName?: string;
    /** Zero-based starting row index of `values[0]` (default `0`). */
    startRowIndex?: number;
    /** Zero-based starting column index of `values[r][0]` (default `0`). */
    startColumnIndex?: number;
    /** Case-sensitive matching (default `false`). */
    matchCase?: boolean;
    /** Require exact full-cell match instead of substring match (default `false`). */
    exactMatch?: boolean;
}

/** A cell match returned by `findCells`. */
export interface CellMatch {
    /** Cell address in A1 notation (with sheet prefix when `sheetName` was provided). */
    a1: string;
    /** Zero-based row index in the sheet. */
    rowIndex: number;
    /** Zero-based column index in the sheet. */
    columnIndex: number;
    /** Exact cell value at this location. */
    value: CellValue;
}

/** Resolved sheet, coordinate range, and A1 location for a spreadsheet `CommentThread`. */
export interface CommentLocation {
    /** Anchor ID matching `CommentThread.anchorId`. */
    anchorId: string;
    /** Numeric sheet ID holding the anchored cell. */
    sheetId: number;
    /** Visible tab title of the sheet holding the anchored cell. */
    sheetTitle: string;
    /** Zero-based grid range anchored by this comment. */
    range: GridRange;
    /** Formatted A1 address (e.g. `"Deals!C2"` or `"'Q1 Sales'!B4"`), or `""` if the anchor range cannot be formatted (e.g. untitled whole-sheet or malformed bounds). */
    a1: string;
}
