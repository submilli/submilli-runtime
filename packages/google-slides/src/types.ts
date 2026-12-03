// Strongly-typed Google Slides API v1 domain model and batchUpdate surface.

/** CSS hex color string in `#RRGGBB` or `#RGB` form (normalized to `#rrggbb` on read). */
export type ColorHex = string;

export type PageType = "SLIDE" | "MASTER" | "LAYOUT" | "NOTES" | "NOTES_MASTER";

export type PredefinedLayout =
    | "PREDEFINED_LAYOUT_UNSPECIFIED"
    | "BLANK"
    | "CAPTION_ONLY"
    | "TITLE"
    | "TITLE_AND_BODY"
    | "TITLE_AND_TWO_COLUMNS"
    | "TITLE_ONLY"
    | "SECTION_HEADER"
    | "SECTION_TITLE_AND_DESCRIPTION"
    | "ONE_COLUMN_TEXT"
    | "MAIN_POINT"
    | "BIG_NUMBER";

export type ThumbnailMimeType = "PNG";

export type ThumbnailSize = "THUMBNAIL_SIZE_UNSPECIFIED" | "LARGE" | "MEDIUM" | "SMALL" | "WIDTH2000_PX";

export type BaselineOffset = "BASELINE_OFFSET_UNSPECIFIED" | "NONE" | "SUPERSCRIPT" | "SUBSCRIPT";

export type ImageReplaceMethod = "CENTER_INSIDE" | "CENTER_CROP";

export type BulletGlyphPreset =
    | "BULLET_DISC_CIRCLE_SQUARE"
    | "BULLET_DIAMONDX_ARROW3D_SQUARE"
    | "BULLET_CHECKBOX"
    | "BULLET_ARROW_DIAMOND_DISC"
    | "BULLET_STAR_CIRCLE_SQUARE"
    | "BULLET_ARROW3D_CIRCLE_SQUARE"
    | "BULLET_LEFTTRIANGLE_DIAMOND_DISC"
    | "BULLET_DIAMONDX_HOLLOWDIAMOND_SQUARE"
    | "BULLET_DIAMOND_CIRCLE_SQUARE"
    | "NUMBERED_DIGIT_ALPHA_ROMAN"
    | "NUMBERED_DIGIT_ALPHA_ROMAN_PARENS"
    | "NUMBERED_DIGIT_NESTED"
    | "NUMBERED_UPPERALPHA_ALPHA_ROMAN"
    | "NUMBERED_UPPERROMAN_UPPERALPHA_DIGIT"
    | "NUMBERED_ZERODIGIT_ALPHA_ROMAN";

export interface SizePt {
    widthPt?: number;
    heightPt?: number;
}

export interface AffineTransform {
    scaleX: number;
    scaleY: number;
    shearX: number;
    shearY: number;
    translateXPt: number;
    translateYPt: number;
}

export type Link =
    | { kind: "url"; url: string }
    | { kind: "relativeSlide"; relativeLink: string }
    | { kind: "pageObjectId"; pageObjectId: string }
    | { kind: "slideIndex"; slideIndex: number };

export interface TextStyle {
    bold?: boolean;
    italic?: boolean;
    underline?: boolean;
    strikethrough?: boolean;
    smallCaps?: boolean;
    fontFamily?: string;
    fontSizePt?: number;
    foregroundColor?: ColorHex;
    backgroundColor?: ColorHex;
    baselineOffset?: BaselineOffset;
    link?: Link;
}

export interface TextStylePatch {
    bold?: boolean | null;
    italic?: boolean | null;
    underline?: boolean | null;
    strikethrough?: boolean | null;
    smallCaps?: boolean | null;
    fontFamily?: string | null;
    fontSizePt?: number | null;
    foregroundColor?: ColorHex | null;
    backgroundColor?: ColorHex | null;
    baselineOffset?: BaselineOffset | null;
    link?: Link | null;
}

export type TextElementContent =
    | { kind: "textRun"; text: string; style: TextStyle }
    | { kind: "paragraphMarker"; bulletListId?: string; nestingLevel?: number }
    | { kind: "autoText"; autoTextType: string; text: string; style: TextStyle };

export interface TextElement {
    startIndex: number;
    endIndex: number;
    content: TextElementContent;
}

export interface TextContent {
    textElements: TextElement[];
    /** Concatenated plain text of all text runs and auto-text elements (without trailing API newline). */
    plainText: string;
}

export interface Placeholder {
    type: string;
    index?: number;
    parentObjectId?: string;
}

export interface Shape {
    shapeType: string;
    text?: TextContent;
    placeholder?: Placeholder;
    /** Plain text extracted from `text`, or `""` when the shape has no text. */
    plainText: string;
}

export interface TableCell {
    rowIndex: number;
    columnIndex: number;
    rowSpan: number;
    columnSpan: number;
    text?: TextContent;
    /** Plain text extracted from `text`, or `""` when the cell is empty. */
    plainText: string;
}

export interface TableRow {
    rowHeightPt?: number;
    tableCells: TableCell[];
}

export interface Table {
    rows: number;
    columns: number;
    tableRows: TableRow[];
}

export interface Image {
    contentUrl?: string;
    sourceUrl?: string;
}

export interface Video {
    source?: string;
    id?: string;
    url?: string;
}

export interface Line {
    lineType?: string;
    lineCategory?: string;
}

export interface SheetsChart {
    spreadsheetId: string;
    chartId: number;
    contentUrl?: string;
}

export interface SpeakerSpotlight {}

export type PageElementContent =
    | { kind: "shape"; shape: Shape }
    | { kind: "table"; table: Table }
    | { kind: "image"; image: Image }
    | { kind: "video"; video: Video }
    | { kind: "line"; line: Line }
    | { kind: "sheetsChart"; sheetsChart: SheetsChart }
    | { kind: "elementGroup"; children: PageElement[] }
    | { kind: "wordArt"; renderedText: string }
    | { kind: "speakerSpotlight"; speakerSpotlight: SpeakerSpotlight }
    | { kind: "unknown" };

export interface PageElement {
    objectId: string;
    title?: string;
    description?: string;
    size?: SizePt;
    transform?: AffineTransform;
    content: PageElementContent;
}

export interface NotesProperties {
    speakerNotesObjectId?: string;
}

export interface SlideProperties {
    layoutObjectId?: string;
    masterObjectId?: string;
    notesPage?: Page;
    isSkipped: boolean;
}

export interface LayoutProperties {
    masterObjectId?: string;
    name?: string;
    displayName?: string;
}

export interface MasterProperties {
    displayName?: string;
}

export interface Page {
    objectId: string;
    pageType: PageType;
    revisionId?: string;
    pageElements: PageElement[];
    slideProperties?: SlideProperties;
    layoutProperties?: LayoutProperties;
    masterProperties?: MasterProperties;
    notesProperties?: NotesProperties;
}

export interface Presentation {
    presentationId: string;
    title: string;
    revisionId: string;
    locale?: string;
    pageSize?: SizePt;
    slides: Page[];
    masters: Page[];
    layouts: Page[];
    notesMaster?: Page;
}

export interface Thumbnail {
    contentUrl: string;
    width: number;
    height: number;
}

export interface ExtractedSlideText {
    /** Zero-based slide index in `presentation.slides`. */
    slideIndex: number;
    /** One-based slide number for human display. */
    slideNumber: number;
    slideObjectId: string;
    isSkipped: boolean;
    /** Best-effort slide title from the title/centered-title placeholder or first non-empty shape. */
    title: string;
    /** Non-empty plain-text blocks from shapes and word art on the slide (including grouped elements). */
    texts: string[];
    /** Extracted tables on the slide, each as a 2D array of cell strings (`rows[r][c]`). */
    tables: string[][][];
    speakerNotesObjectId?: string;
    speakerNotes: string;
    /** Combined text from slide elements and tables (excluding speaker notes). */
    allText: string;
}

export interface ExtractedPresentationText {
    presentationId: string;
    title: string;
    revisionId: string;
    slides: ExtractedSlideText[];
    /** Full presentation text across all slides (including speaker notes when present). */
    plainText: string;
}

export interface SpeakerNotes {
    speakerNotesObjectId?: string;
    text: string;
}

export interface FindTextOptions {
    matchCase?: boolean;
    includeSpeakerNotes?: boolean;
    slideObjectId?: string;
}

export interface SlideTextMatch {
    slideIndex: number;
    slideObjectId: string;
    objectId: string;
    inSpeakerNotes: boolean;
    /** Present when the match is inside a table cell; pass directly to `batchUpdate`. */
    cellLocation?: TableCellLocationInput;
    text: string;
    startIndex: number;
    endIndex: number;
}

export interface GetThumbnailOptions {
    mimeType?: ThumbnailMimeType;
    thumbnailSize?: ThumbnailSize;
}

export interface CreatePresentationOptions {
    pageSize?: SizePt;
    locale?: string;
}

export interface TextReplacement {
    find: string;
    replace: string;
    matchCase?: boolean;
    pageObjectIds?: string[];
}

export interface ReplaceAllTextOptions {
    pageObjectIds?: string[];
    requiredRevisionId?: string;
}

export interface ReplaceAllTextResult {
    presentationId: string;
    revisionId: string;
    totalOccurrencesChanged: number;
    occurrencesByRule: number[];
}

export interface UpdateSpeakerNotesOptions {
    requiredRevisionId?: string;
}

export interface UpdateSpeakerNotesResult {
    presentationId: string;
    slideObjectId: string;
    speakerNotesObjectId: string;
    revisionId: string;
}

export interface ObjectIdMapping {
    sourceObjectId: string;
    copyObjectId: string;
}

export interface DuplicateSlideOptions {
    /** Optional mapping of source element object IDs to desired copy object IDs. */
    objectIds?: ObjectIdMapping[];
    requiredRevisionId?: string;
}

export interface DuplicateSlideResult {
    presentationId: string;
    sourceSlideObjectId: string;
    newSlideObjectId: string;
    revisionId: string;
}

export interface DeleteSlideOptions {
    requiredRevisionId?: string;
}

export interface DeleteSlideResult {
    presentationId: string;
    deletedSlideObjectId: string;
    revisionId: string;
}

export interface TextRangeInput {
    type: "FIXED_RANGE" | "FROM_START_INDEX" | "ALL";
    startIndex?: number;
    endIndex?: number;
}

export interface TableCellLocationInput {
    rowIndex: number;
    columnIndex: number;
}

export interface ElementTransformInput {
    xPt?: number;
    yPt?: number;
    scaleX?: number;
    scaleY?: number;
}

export interface ReplaceAllTextUpdate {
    kind: "replaceAllText";
    find: string;
    replace: string;
    matchCase?: boolean;
    pageObjectIds?: string[];
}

export interface InsertTextUpdate {
    kind: "insertText";
    objectId: string;
    text: string;
    insertionIndex?: number;
    cellLocation?: TableCellLocationInput;
}

export interface DeleteTextUpdate {
    kind: "deleteText";
    objectId: string;
    textRange: TextRangeInput;
    cellLocation?: TableCellLocationInput;
}

export interface UpdateTextStyleUpdate {
    kind: "updateTextStyle";
    objectId: string;
    style: TextStylePatch;
    textRange?: TextRangeInput;
    cellLocation?: TableCellLocationInput;
}

export interface CreateParagraphBulletsUpdate {
    kind: "createParagraphBullets";
    objectId: string;
    bulletPreset?: BulletGlyphPreset;
    textRange?: TextRangeInput;
    cellLocation?: TableCellLocationInput;
}

export interface DeleteParagraphBulletsUpdate {
    kind: "deleteParagraphBullets";
    objectId: string;
    textRange?: TextRangeInput;
    cellLocation?: TableCellLocationInput;
}

export interface CreateSlideUpdate {
    kind: "createSlide";
    objectId?: string;
    insertionIndex?: number;
    predefinedLayout?: PredefinedLayout;
    layoutId?: string;
}

export interface DuplicateObjectUpdate {
    kind: "duplicateObject";
    objectId: string;
    objectIds?: ObjectIdMapping[];
}

export interface DeleteObjectUpdate {
    kind: "deleteObject";
    objectId: string;
}

export interface UpdateSlidesPositionUpdate {
    kind: "updateSlidesPosition";
    slideObjectIds: string[];
    insertionIndex: number;
}

export interface CreateShapeUpdate {
    kind: "createShape";
    objectId?: string;
    shapeType: string;
    pageObjectId: string;
    size?: SizePt;
    transform?: ElementTransformInput;
}

export interface CreateImageUpdate {
    kind: "createImage";
    objectId?: string;
    url: string;
    pageObjectId: string;
    size?: SizePt;
    transform?: ElementTransformInput;
}

export interface ReplaceAllShapesWithImageUpdate {
    kind: "replaceAllShapesWithImage";
    imageUrl: string;
    containsText: string;
    matchCase?: boolean;
    imageReplaceMethod?: ImageReplaceMethod;
    pageObjectIds?: string[];
}

export interface ReplaceImageUpdate {
    kind: "replaceImage";
    imageObjectId: string;
    url: string;
    imageReplaceMethod?: ImageReplaceMethod;
}

export interface CreateTableUpdate {
    kind: "createTable";
    objectId?: string;
    pageObjectId: string;
    rows: number;
    columns: number;
    size?: SizePt;
    transform?: ElementTransformInput;
}

export interface InsertTableRowsUpdate {
    kind: "insertTableRows";
    tableObjectId: string;
    cellLocation: TableCellLocationInput;
    insertBelow?: boolean;
    number?: number;
}

export interface InsertTableColumnsUpdate {
    kind: "insertTableColumns";
    tableObjectId: string;
    cellLocation: TableCellLocationInput;
    insertRight?: boolean;
    number?: number;
}

export interface DeleteTableRowUpdate {
    kind: "deleteTableRow";
    tableObjectId: string;
    cellLocation: TableCellLocationInput;
}

export interface DeleteTableColumnUpdate {
    kind: "deleteTableColumn";
    tableObjectId: string;
    cellLocation: TableCellLocationInput;
}

export interface UpdatePageElementAltTextUpdate {
    kind: "updatePageElementAltText";
    objectId: string;
    title?: string;
    description?: string;
}

export interface UpdateSlidePropertiesUpdate {
    kind: "updateSlideProperties";
    objectId: string;
    isSkipped: boolean;
}

/**
 * Typed escape hatch for any Google Slides API v1 `batchUpdate` request type not covered
 * by a dedicated `SlideUpdate` variant. `requestType` is surfaced in the capability check's
 * `requestTypes` field so Blueprint policies can restrict allowed operations.
 */
export interface RawSlideUpdate {
    kind: "raw";
    requestType: string;
    /** JSON-encoded object body for the Slides API v1 request (e.g. `JSON.stringify({ objectId: "chart_1" })`). */
    payloadJson: string;
}

export type SlideUpdate =
    | ReplaceAllTextUpdate
    | InsertTextUpdate
    | DeleteTextUpdate
    | UpdateTextStyleUpdate
    | CreateParagraphBulletsUpdate
    | DeleteParagraphBulletsUpdate
    | CreateSlideUpdate
    | DuplicateObjectUpdate
    | DeleteObjectUpdate
    | UpdateSlidesPositionUpdate
    | CreateShapeUpdate
    | CreateImageUpdate
    | ReplaceAllShapesWithImageUpdate
    | ReplaceImageUpdate
    | CreateTableUpdate
    | InsertTableRowsUpdate
    | InsertTableColumnsUpdate
    | DeleteTableRowUpdate
    | DeleteTableColumnUpdate
    | UpdatePageElementAltTextUpdate
    | UpdateSlidePropertiesUpdate
    | RawSlideUpdate;

export interface BatchUpdateOptions {
    requiredRevisionId?: string;
}

export type UpdateReply =
    | { kind: "empty" }
    | { kind: "createSlide"; objectId: string }
    | { kind: "createShape"; objectId: string }
    | { kind: "createTable"; objectId: string }
    | { kind: "createImage"; objectId: string }
    | { kind: "duplicateObject"; objectId: string }
    | { kind: "replaceAllText"; occurrencesChanged: number }
    | { kind: "replaceAllShapesWithImage"; occurrencesChanged: number }
    | { kind: "unknown"; raw: Record<string, unknown> };

export interface BatchUpdateResult {
    presentationId: string;
    revisionId: string;
    replies: UpdateReply[];
}
