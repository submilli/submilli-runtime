// Complete typed model of the Google Docs REST API v1:
// - Every document component (tabs, body, structural elements, all 11 inline
//   paragraph elements, tables, headers/footers/footnotes as unified segments,
//   lists, named styles, named ranges, inline & positioned objects, and styles)
// - Every batchUpdate mutation as a discriminated union (`DocUpdate`) with
//   automatic field-mask derivation and `null` to clear style properties
// - High-level typed `DocBlock` structured writing without UTF-16 index math
// - Pure inspection results (`TextMatch`, `ExtractedTable`)

// ---------------------------------------------------------------------------
// Colors, enums, and common value types
// ---------------------------------------------------------------------------

/**
 * CSS hex color string accepted by style writes and returned on readback,
 * e.g. `"#1a73e8"` (3-digit `"#f00"` is also accepted on writes).
 */
export type ColorHex = string;

/** How Google Docs renders suggested edits in `getDocument`. */
export type SuggestionsViewMode =
    | "DEFAULT_FOR_CURRENT_ACCESS"
    | "SUGGESTIONS_INLINE"
    | "PREVIEW_SUGGESTIONS_ACCEPTED"
    | "PREVIEW_WITHOUT_SUGGESTIONS";

/** How Google Docs returns comment and suggestion threads in `getDocument`. */
export type CommentsViewMode =
    | "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS"
    | "COMMENTS_VIEW_MODE_OMITTED"
    | "COMMENTS_VIEW_MODE_INCLUDED";

/** Whether `batchUpdate` mutations apply directly or as suggested edits. */
export type WriteMode = "EDIT" | "SUGGEST";

/** Status of a Google Docs comment thread. */
export type CommentThreadStatus = "OPEN" | "RESOLVED";

/** Status of a Google Docs suggestion thread. */
export type SuggestionThreadStatus = "OPEN" | "ACCEPTED" | "REJECTED";

/** Action attached to a comment reply post. */
export type CommentAction = "RESOLVE" | "REOPEN";

/** Action recorded on a suggestion thread post. */
export type SuggestionAction = "ACCEPT" | "REJECT";

/** Overall status of comment updates in a `batchUpdate` response. */
export type CommentUpdateState =
    | "COMMENT_UPDATE_STATE_UNSPECIFIED"
    | "NO_UPDATES_REQUESTED"
    | "ALL_SAVED"
    | "ALL_FAILED_UNKNOWN_REASON";

/** Built-in paragraph named styles. */
export type NamedStyleType =
    | "NAMED_STYLE_TYPE_UNSPECIFIED"
    | "NORMAL_TEXT"
    | "TITLE"
    | "SUBTITLE"
    | "HEADING_1"
    | "HEADING_2"
    | "HEADING_3"
    | "HEADING_4"
    | "HEADING_5"
    | "HEADING_6";

/** Horizontal paragraph alignment. */
export type Alignment =
    | "ALIGNMENT_UNSPECIFIED"
    | "START"
    | "CENTER"
    | "END"
    | "JUSTIFIED";

/** Paragraph or section text direction. */
export type ContentDirection =
    | "CONTENT_DIRECTION_UNSPECIFIED"
    | "LEFT_TO_RIGHT"
    | "RIGHT_TO_LEFT";

/** How vertical spacing collapses between paragraphs of the same style. */
export type SpacingMode =
    | "SPACING_MODE_UNSPECIFIED"
    | "NEVER_COLLAPSE"
    | "COLLAPSE_LISTS";

/** Vertical baseline offset for superscript and subscript text. */
export type BaselineOffset =
    | "BASELINE_OFFSET_UNSPECIFIED"
    | "NONE"
    | "SUPERSCRIPT"
    | "SUBSCRIPT";

/** Border line dash pattern. */
export type DashStyle =
    | "DASH_STYLE_UNSPECIFIED"
    | "SOLID"
    | "DOT"
    | "DASH";

/** Kind of section break. */
export type SectionType = "CONTINUOUS" | "NEXT_PAGE";

/** Column separator line between multi-column section columns. */
export type ColumnSeparatorStyle =
    | "COLUMN_SEPARATOR_STYLE_UNSPECIFIED"
    | "NONE"
    | "BETWEEN_EACH_COLUMN";

/** Vertical alignment of content inside a table cell. */
export type ContentAlignment =
    | "CONTENT_ALIGNMENT_UNSPECIFIED"
    | "TOP"
    | "MIDDLE"
    | "BOTTOM";

/** How a table column's width is computed. */
export type ColumnWidthType =
    | "WIDTH_TYPE_UNSPECIFIED"
    | "EVENLY_DISTRIBUTED"
    | "FIXED_WIDTH";

/** How `replaceImage` fits the replacement image into the existing bounds. */
export type ImageReplaceMethod =
    | "IMAGE_REPLACE_METHOD_UNSPECIFIED"
    | "CENTER_CROPPED";

/** Preset bullet and numbering styles for `createParagraphBullets`. */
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
    | "NUMBERED_DECIMAL_ALPHA_ROMAN"
    | "NUMBERED_DECIMAL_ALPHA_ROMAN_PARENS"
    | "NUMBERED_DECIMAL_NESTED"
    | "NUMBERED_UPPERALPHA_ALPHA_ROMAN"
    | "NUMBERED_UPPERROMAN_UPPERALPHA_DECIMAL"
    | "NUMBERED_ZERODECIMAL_ALPHA_ROMAN";

/** Display date format for date smart chips. */
export type DateFormat =
    | "DATE_FORMAT_UNSPECIFIED"
    | "DATE_FORMAT_CUSTOM"
    | "DATE_FORMAT_MONTH_DAY_ABBREVIATED"
    | "DATE_FORMAT_MONTH_DAY_FULL"
    | "DATE_FORMAT_MONTH_DAY_YEAR_ABBREVIATED"
    | "DATE_FORMAT_ISO8601";

/** Display time format for date smart chips. */
export type TimeFormat =
    | "TIME_FORMAT_UNSPECIFIED"
    | "TIME_FORMAT_DISABLED"
    | "TIME_FORMAT_HOUR_MINUTE"
    | "TIME_FORMAT_HOUR_MINUTE_TIMEZONE";

/** A hyperlink target on text or an image. */
export type Link =
    | { kind: "url"; url: string }
    | { kind: "bookmark"; bookmarkId: string; tabId?: string }
    | { kind: "heading"; headingId: string; tabId?: string }
    | { kind: "tab"; tabId: string };

/** Border formatting for a paragraph edge. */
export interface ParagraphBorder {
    /** Border color as a CSS hex string, e.g. `"#dadce0"`. */
    color?: ColorHex;
    /** Border stroke width in points. */
    widthPt?: number;
    /** Padding between the border and paragraph text in points. */
    paddingPt?: number;
    /** Dash style (`SOLID`, `DOT`, `DASH`). */
    dashStyle?: string;
}

/** Border formatting for a table cell edge. */
export interface TableCellBorder {
    /** Border color as a CSS hex string, e.g. `"#dadce0"`. */
    color?: ColorHex;
    /** Border stroke width in points. */
    widthPt?: number;
    /** Dash style (`SOLID`, `DOT`, `DASH`). */
    dashStyle?: string;
}

/** A paragraph tab stop. */
export interface TabStop {
    /** Distance from the start margin in points. */
    offsetPt: number;
    /** Tab stop alignment (`START`, `CENTER`, `END`). */
    alignment: string;
}

/** Font family and numeric weight (100..900, 400 = normal). */
export interface WeightedFontFamily {
    /** Font family name, e.g. `"Arial"` or `"Roboto Mono"`. */
    fontFamily: string;
    /** Numeric weight 100..900 (400 is normal, 700 is bold). */
    weight?: number;
}

/** Width and height in points. */
export interface SizePt {
    /** Width in points. */
    widthPt?: number;
    /** Height in points. */
    heightPt?: number;
}

/** One column configuration inside a multi-column section. */
export interface SectionColumnProperties {
    /** Column width in points. */
    widthPt?: number;
    /** Padding after the column in points. */
    paddingEndPt?: number;
}

// ---------------------------------------------------------------------------
// Read model: Styles
// ---------------------------------------------------------------------------

/** Character-level formatting on a text run or inline element. */
export interface TextStyle {
    /** Bold weight. */
    bold?: boolean;
    /** Italic style. */
    italic?: boolean;
    /** Underlined text. */
    underline?: boolean;
    /** Strikethrough text. */
    strikethrough?: boolean;
    /** Small-caps rendering. */
    smallCaps?: boolean;
    /** Highlight / background color as CSS hex, e.g. `"#fef7e0"`. */
    backgroundColor?: ColorHex;
    /** Text color as CSS hex, e.g. `"#1a73e8"`. */
    foregroundColor?: ColorHex;
    /** Font size in points. */
    fontSizePt?: number;
    /** Font family and weight. */
    weightedFontFamily?: WeightedFontFamily;
    /** Baseline offset (`NONE`, `SUPERSCRIPT`, `SUBSCRIPT`). */
    baselineOffset?: string;
    /** Hyperlink target, if linked. */
    link?: Link;
}

/** Paragraph-level formatting. */
export interface ParagraphStyle {
    /** Anchor ID when the paragraph is a heading. */
    headingId?: string;
    /** Named style (`NORMAL_TEXT`, `TITLE`, `SUBTITLE`, `HEADING_1`..`HEADING_6`). */
    namedStyleType?: string;
    /** Horizontal alignment (`START`, `CENTER`, `END`, `JUSTIFIED`). */
    alignment?: string;
    /** Line spacing percentage (100 = single, 115 = 1.15, 200 = double). */
    lineSpacing?: number;
    /** Text direction (`LEFT_TO_RIGHT`, `RIGHT_TO_LEFT`). */
    direction?: string;
    /** Vertical spacing mode (`NEVER_COLLAPSE`, `COLLAPSE_LISTS`). */
    spacingMode?: string;
    /** Space above the paragraph in points. */
    spaceAbovePt?: number;
    /** Space below the paragraph in points. */
    spaceBelowPt?: number;
    /** Border between identical adjacent paragraphs. */
    borderBetween?: ParagraphBorder;
    /** Top paragraph border. */
    borderTop?: ParagraphBorder;
    /** Bottom paragraph border. */
    borderBottom?: ParagraphBorder;
    /** Left paragraph border. */
    borderLeft?: ParagraphBorder;
    /** Right paragraph border. */
    borderRight?: ParagraphBorder;
    /** First-line indentation in points. */
    indentFirstLinePt?: number;
    /** Start-side indentation in points. */
    indentStartPt?: number;
    /** End-side indentation in points. */
    indentEndPt?: number;
    /** Configured tab stops. */
    tabStops?: TabStop[];
    /** Keep all lines of this paragraph on the same page. */
    keepLinesTogether?: boolean;
    /** Keep this paragraph on the same page as the next paragraph. */
    keepWithNext?: boolean;
    /** Avoid single orphan/widow lines across page breaks. */
    avoidWidowAndOrphan?: boolean;
    /** Paragraph background shading color as CSS hex. */
    shadingColor?: ColorHex;
    /** Force a page break before this paragraph. */
    pageBreakBefore?: boolean;
}

/** Section-level page layout and headers/footers. */
export interface SectionStyle {
    /** Column definitions for multi-column sections. */
    columnProperties: SectionColumnProperties[];
    /** Separator line between columns (`NONE`, `BETWEEN_EACH_COLUMN`). */
    columnSeparatorStyle?: string;
    /** Section text direction (`LEFT_TO_RIGHT`, `RIGHT_TO_LEFT`). */
    contentDirection?: string;
    /** Top page margin in points. */
    marginTopPt?: number;
    /** Bottom page margin in points. */
    marginBottomPt?: number;
    /** Right page margin in points. */
    marginRightPt?: number;
    /** Left page margin in points. */
    marginLeftPt?: number;
    /** Header margin in points. */
    marginHeaderPt?: number;
    /** Footer margin in points. */
    marginFooterPt?: number;
    /** Section break kind (`CONTINUOUS`, `NEXT_PAGE`). */
    sectionType?: string;
    /** Segment ID of the default header for this section. */
    defaultHeaderId?: string;
    /** Segment ID of the default footer for this section. */
    defaultFooterId?: string;
    /** Segment ID of the first-page header. */
    firstPageHeaderId?: string;
    /** Segment ID of the first-page footer. */
    firstPageFooterId?: string;
    /** Segment ID of the even-page header. */
    evenPageHeaderId?: string;
    /** Segment ID of the even-page footer. */
    evenPageFooterId?: string;
    /** Whether the first page uses a distinct header/footer. */
    useFirstPageHeaderFooter?: boolean;
    /** Starting page number for this section. */
    pageNumberStart?: number;
    /** Whether page orientation is flipped (landscape). */
    flipPageOrientation?: boolean;
}

/** Document-wide (or tab-wide) page setup and default headers/footers. */
export interface DocumentStyle {
    /** Page background color as CSS hex. */
    backgroundColor?: ColorHex;
    /** Segment ID of the default header. */
    defaultHeaderId?: string;
    /** Segment ID of the default footer. */
    defaultFooterId?: string;
    /** Segment ID of the even-page header. */
    evenPageHeaderId?: string;
    /** Segment ID of the even-page footer. */
    evenPageFooterId?: string;
    /** Segment ID of the first-page header. */
    firstPageHeaderId?: string;
    /** Segment ID of the first-page footer. */
    firstPageFooterId?: string;
    /** Whether the first page uses a distinct header/footer. */
    useFirstPageHeaderFooter?: boolean;
    /** Whether even pages use distinct headers/footers. */
    useEvenPageHeaderFooter?: boolean;
    /** Starting page number. */
    pageNumberStart?: number;
    /** Top page margin in points. */
    marginTopPt?: number;
    /** Bottom page margin in points. */
    marginBottomPt?: number;
    /** Right page margin in points. */
    marginRightPt?: number;
    /** Left page margin in points. */
    marginLeftPt?: number;
    /** Page width and height in points. */
    pageSize?: SizePt;
    /** Header margin in points. */
    marginHeaderPt?: number;
    /** Footer margin in points. */
    marginFooterPt?: number;
    /** Whether custom header/footer margins are active. */
    useCustomHeaderFooterMargins?: boolean;
    /** Whether page orientation is flipped (landscape). */
    flipPageOrientation?: boolean;
}

/** Column sizing properties inside a table. */
export interface TableColumnProperties {
    /** Width mode (`EVENLY_DISTRIBUTED`, `FIXED_WIDTH`). */
    widthType?: string;
    /** Explicit column width in points when `widthType` is `FIXED_WIDTH`. */
    widthPt?: number;
}

/** Table-level style. */
export interface TableStyle {
    /** Per-column width properties. */
    tableColumnProperties: TableColumnProperties[];
}

/** Row-level style inside a table. */
export interface TableRowStyle {
    /** Minimum height of the row in points. */
    minRowHeightPt?: number;
    /** True when the row repeats as a table header across page breaks. */
    tableHeader?: boolean;
    /** True when the row is prevented from splitting across pages. */
    preventOverflow?: boolean;
}

/** Cell-level style inside a table. */
export interface TableCellStyle {
    /** Number of rows spanned by this cell. */
    rowSpan?: number;
    /** Number of columns spanned by this cell. */
    columnSpan?: number;
    /** Cell fill color as CSS hex. */
    backgroundColor?: ColorHex;
    /** Left cell border. */
    borderLeft?: TableCellBorder;
    /** Right cell border. */
    borderRight?: TableCellBorder;
    /** Top cell border. */
    borderTop?: TableCellBorder;
    /** Bottom cell border. */
    borderBottom?: TableCellBorder;
    /** Left cell padding in points. */
    paddingLeftPt?: number;
    /** Right cell padding in points. */
    paddingRightPt?: number;
    /** Top cell padding in points. */
    paddingTopPt?: number;
    /** Bottom cell padding in points. */
    paddingBottomPt?: number;
    /** Vertical alignment (`TOP`, `MIDDLE`, `BOTTOM`). */
    contentAlignment?: string;
}

// ---------------------------------------------------------------------------
// Read model: Document structure (tabs, body, structural & paragraph elements)
// ---------------------------------------------------------------------------

/** List bullet metadata attached to a paragraph. */
export interface Bullet {
    /** Key into `DocumentTab.lists`. */
    listId: string;
    /** Zero-based nesting depth (0..8). */
    nestingLevel: number;
}

/** Discriminated union of all 11 Google Docs inline paragraph element payloads. */
export type ParagraphElementContent =
    | { kind: "textRun"; text: string }
    | { kind: "autoText"; type: string }
    | { kind: "pageBreak" }
    | { kind: "columnBreak" }
    | { kind: "footnoteReference"; footnoteId: string; footnoteNumber: string }
    | { kind: "horizontalRule" }
    | { kind: "equation" }
    | { kind: "inlineObject"; inlineObjectId: string }
    | { kind: "person"; personId: string; email: string; name: string }
    | { kind: "richLink"; richLinkId: string; title: string; uri: string; mimeType: string }
    | {
          kind: "date";
          dateId: string;
          displayText: string;
          timestamp: string;
          dateFormat?: string;
          timeFormat?: string;
          timeZoneId: string;
          locale: string;
      };

/** One inline fragment inside a paragraph (text run, break, image ref, smart chip, etc.). */
export interface ParagraphElement {
    /** Inclusive UTF-16 start index. */
    startIndex: number;
    /** Exclusive UTF-16 end index. */
    endIndex: number;
    /** Discriminated payload for this inline element (11 Google Docs kinds). */
    content: ParagraphElementContent;
    /** Character formatting on this element. */
    textStyle: TextStyle;
    /** Active suggestion insertion IDs, when reading in suggestions mode. */
    suggestedInsertionIds: string[];
    /** Active suggestion deletion IDs, when reading in suggestions mode. */
    suggestedDeletionIds: string[];
}

/** A paragraph block terminated by a newline character. */
export interface Paragraph {
    /** Ordered inline elements in this paragraph. */
    elements: ParagraphElement[];
    /** Paragraph-level layout and named style. */
    paragraphStyle: ParagraphStyle;
    /** Present when this paragraph is a list item. */
    bullet?: Bullet;
    /** IDs of floating positioned objects anchored to this paragraph. */
    positionedObjectIds: string[];
}

/** A cell inside a table row. */
export interface TableCell {
    /** Inclusive UTF-16 start index of the cell. */
    startIndex: number;
    /** Exclusive UTF-16 end index of the cell. */
    endIndex: number;
    /** Paragraphs contained in this cell. */
    content: ParagraphBlockElement[];
    /** Cell borders, shading, padding, and span. */
    tableCellStyle: TableCellStyle;
}

/** A row inside a table. */
export interface TableRow {
    /** Inclusive UTF-16 start index of the row. */
    startIndex: number;
    /** Exclusive UTF-16 end index of the row. */
    endIndex: number;
    /** Ordered cells in this row. */
    tableCells: TableCell[];
    /** Row height and header flags. */
    tableRowStyle: TableRowStyle;
}

/** A table grid in the document. */
export interface Table {
    /** Number of rows. */
    rows: number;
    /** Number of columns. */
    columns: number;
    /** Ordered table rows. */
    tableRows: TableRow[];
    /** Column width properties. */
    tableStyle: TableStyle;
}

/** A section break demarcating a document section. */
export interface SectionBreak {
    /** Section page setup and header/footer references. */
    sectionStyle: SectionStyle;
}

/** One entry inside a table of contents block. */
export interface TableOfContentsEntry {
    /** Inclusive UTF-16 start index of the entry. */
    startIndex: number;
    /** Exclusive UTF-16 end index of the entry. */
    endIndex: number;
    /** Plain text of the entry. */
    text: string;
    /** Optional heading/bookmark link target. */
    link?: Link;
}

/** A table of contents block. */
export interface TableOfContents {
    /** Ordered TOC entries. */
    entries: TableOfContentsEntry[];
}

/** Structural element holding a section break. */
export interface SectionBreakElement {
    /** Discriminant: `"sectionBreak"`. */
    kind: "sectionBreak";
    /** Inclusive UTF-16 start index. */
    startIndex: number;
    /** Exclusive UTF-16 end index. */
    endIndex: number;
    /** Section break payload. */
    sectionBreak: SectionBreak;
}

/** Structural element holding a paragraph. */
export interface ParagraphBlockElement {
    /** Discriminant: `"paragraph"`. */
    kind: "paragraph";
    /** Inclusive UTF-16 start index. */
    startIndex: number;
    /** Exclusive UTF-16 end index. */
    endIndex: number;
    /** Paragraph payload. */
    paragraph: Paragraph;
}

/** Structural element holding a table. */
export interface TableBlockElement {
    /** Discriminant: `"table"`. */
    kind: "table";
    /** Inclusive UTF-16 start index. */
    startIndex: number;
    /** Exclusive UTF-16 end index. */
    endIndex: number;
    /** Table payload. */
    table: Table;
}

/** Structural element holding a table of contents. */
export interface TableOfContentsElement {
    /** Discriminant: `"tableOfContents"`. */
    kind: "tableOfContents";
    /** Inclusive UTF-16 start index. */
    startIndex: number;
    /** Exclusive UTF-16 end index. */
    endIndex: number;
    /** Table of contents payload. */
    tableOfContents: TableOfContents;
}

/** Discriminated union of all 4 Google Docs structural elements. */
export type StructuralElement =
    | SectionBreakElement
    | ParagraphBlockElement
    | TableBlockElement
    | TableOfContentsElement;

/** The main body content of a document tab. */
export interface Body {
    /** Ordered structural elements in the body. */
    content: StructuralElement[];
}

/** A header, footer, or footnote segment keyed by its `segmentId`. */
export interface DocumentSegment {
    /** Segment ID (headerId, footerId, or footnoteId) usable directly as `segmentId` in `batchUpdate`. */
    id: string;
    /** Which segment kind this entry represents. */
    kind: "header" | "footer" | "footnote";
    /** Ordered structural elements inside this segment. */
    content: StructuralElement[];
}

/** A named style definition (e.g. Heading 1, Normal Text). */
export interface NamedStyle {
    /** Named style identifier (`NORMAL_TEXT`, `HEADING_1`, etc.). */
    namedStyleType: string;
    /** Default text style for this named style. */
    textStyle: TextStyle;
    /** Default paragraph style for this named style. */
    paragraphStyle: ParagraphStyle;
}

/** Formatting for one nesting level of a list. */
export interface NestingLevel {
    /** Bullet glyph alignment. */
    bulletAlignment?: string;
    /** Numbering/glyph type (`DECIMAL`, `ALPHA`, `ROMAN`, etc.). */
    glyphType?: string;
    /** Format pattern for the glyph, e.g. `"%0."`. */
    glyphFormat?: string;
    /** Literal glyph symbol, e.g. `"●"` or `"☐"`. */
    glyphSymbol?: string;
    /** First-line indent in points. */
    indentFirstLinePt?: number;
    /** Start indent in points. */
    indentStartPt?: number;
    /** First number for ordered lists. */
    startNumber?: number;
    /** Glyph character style. */
    textStyle: TextStyle;
}

/** A list definition referenced by `Bullet.listId`. */
export interface List {
    /** Per-level formatting indexed by nesting level 0..8. */
    nestingLevels: NestingLevel[];
}

// The optional members are `readonly` so that a `TextMatch`, which always has them, is a `DocRange`.
/** A contiguous UTF-16 range inside a segment and optional tab. */
export interface DocRange {
    /** Inclusive start index (UTF-16 code units). */
    startIndex: number;
    /** Exclusive end index (UTF-16 code units). */
    endIndex: number;
    /** Header, footer, or footnote segment ID; omit for the main body. */
    readonly segmentId?: string;
    /** Tab ID; omit for the default tab or when passing `options.tabId` to `batchUpdate`. */
    readonly tabId?: string;
}

/** A programmatically named range in the document. */
export interface NamedRange {
    /** Unique ID of this named range. */
    namedRangeId: string;
    /** User-supplied name (may be shared by multiple ranges). */
    name: string;
    /** Contiguous UTF-16 ranges covered by this named range. */
    ranges: DocRange[];
}

/** Embedded image/object metadata inside an `InlineObject` or `PositionedObject`. */
export interface EmbeddedObject {
    /** Alt-text title. */
    title: string;
    /** Alt-text description. */
    description: string;
    /** Rendered width and height in points. */
    size?: SizePt;
    /** Top margin in points. */
    marginTopPt?: number;
    /** Bottom margin in points. */
    marginBottomPt?: number;
    /** Right margin in points. */
    marginRightPt?: number;
    /** Left margin in points. */
    marginLeftPt?: number;
    /** Temporary Google-hosted image content URI. */
    contentUri: string;
    /** Original source URI when inserted from a URL. */
    sourceUri: string;
    /** Rotation angle in radians. */
    angle?: number;
}

/** An embedded inline object (such as an inline image). */
export interface InlineObject {
    /** Object ID referenced by `inlineObjectId` and `replaceImage`. */
    objectId: string;
    /** Embedded object details and dimensions. */
    embeddedObject: EmbeddedObject;
}

/** A floating positioned object anchored to a paragraph. */
export interface PositionedObject {
    /** Object ID usable with `deletePositionedObject` and `replaceImage`. */
    objectId: string;
    /** Floating wrap layout mode. */
    layout?: string;
    /** Horizontal offset in points. */
    leftOffsetPt?: number;
    /** Vertical offset in points. */
    topOffsetPt?: number;
    /** Embedded object details and dimensions. */
    embeddedObject: EmbeddedObject;
}

/** Metadata for a document tab. */
export interface TabProperties {
    /** Stable tab ID (e.g. `"t.0"`). */
    tabId: string;
    /** User-visible tab title. */
    title: string;
    /** Zero-based tab position among siblings. */
    index: number;
    /** Zero-based nesting depth (0 for top-level tabs). */
    nestingLevel: number;
    /** Parent tab ID when nested. */
    parentTabId?: string;
    /** Optional emoji icon shown next to the tab title. */
    iconEmoji?: string;
}

/** Author of a comment or suggestion post. */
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

/** A single post (head post or reply) inside a comment or suggestion thread. */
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
    /** Comment thread state transition performed by this post, if any. */
    commentAction?: CommentAction;
    /** Suggestion thread state transition performed by this post, if any. */
    suggestionAction?: SuggestionAction;
    /** Email address newly assigned to the thread by this post, if any. */
    assigneeEmail?: string;
    /** True when the post came from an imported document. */
    fromImportedDocument: boolean;
    /** True when the post came from a copied document. */
    fromCopiedDocument: boolean;
    /** True when the post came from a document comparison. */
    fromDocumentComparison: boolean;
}

/** Document ranges bound to a `CommentThread` via `anchorId`. */
export interface CommentAnchor {
    /** Anchor ID referenced by `CommentThread.anchorId`. */
    anchorId: string;
    /** UTF-16 ranges in the document tab highlighted by this anchor. */
    ranges: DocRange[];
}

/** A native Google Docs comment thread (anchored to ranges via `anchorId`). */
export interface CommentThread {
    /** Unique ID of this comment thread. */
    commentId: string;
    /** ID of the `CommentAnchor` in the document tab; empty if unanchored. */
    anchorId: string;
    /**
     * Resolved UTF-16 ranges in the document for this comment's anchor, populated
     * automatically by `getDocument(..., { includeComments: true })` when anchored.
     */
    ranges?: DocRange[];
    /** Plain-text snippet quoted from the document when the comment was created. */
    plainTextQuote: string;
    /** Whether the thread is `"OPEN"` or `"RESOLVED"`. */
    status: CommentThreadStatus;
    /** First post in the thread. */
    headPost: CommentPost;
    /** Replies to `headPost`, in chronological order. */
    replies: CommentPost[];
}

/** A native Google Docs suggestion thread created in suggestion mode. */
export interface SuggestionThread {
    /** Unique ID of this suggestion thread. */
    suggestionId: string;
    /** Whether the suggestion is `"OPEN"`, `"ACCEPTED"`, or `"REJECTED"`. */
    status: SuggestionThreadStatus;
    /** Plain-text summary of the suggested change. */
    summaryText: string;
    /** HTML summary of the suggested change. */
    summaryHtml: string;
    /** Head post created with the suggestion. */
    headPost: CommentPost;
    /** Replies to `headPost`. */
    replies: CommentPost[];
}

/** Content and resources belonging to one document tab. */
export interface DocumentTab {
    /** Main body content of the tab. */
    body: Body;
    /** All headers, footers, and footnotes in this tab, keyed by `segmentId`. */
    segments: Map<string, DocumentSegment>;
    /** Page margins, background, size, and header/footer slot bindings. */
    documentStyle: DocumentStyle;
    /** Named style definitions (Normal text, Heading 1..6, Title, Subtitle). */
    namedStyles: NamedStyle[];
    /** List definitions keyed by `listId`. */
    lists: Map<string, List>;
    /** Named ranges keyed by range name. */
    namedRanges: Map<string, NamedRange[]>;
    /** Inline images and objects keyed by `objectId`. */
    inlineObjects: Map<string, InlineObject>;
    /** Floating positioned objects keyed by `objectId`. */
    positionedObjects: Map<string, PositionedObject>;
    /** Comment anchors keyed by `anchorId` (populated when comments are included). */
    commentAnchors: Map<string, CommentAnchor>;
}

/** A tab in a Google Doc, optionally containing nested child tabs. */
export interface Tab {
    /** Tab ID, title, order, and hierarchy metadata. */
    tabProperties: TabProperties;
    /** Body, segments, styles, lists, named ranges, and embedded objects. */
    documentTab: DocumentTab;
    /** Nested child tabs under this tab. */
    childTabs: Tab[];
}

/** A complete Google Docs document with all tabs populated. */
export interface Document {
    /** Stable document ID (identical to Google Drive `file.id`). */
    documentId: string;
    /** Document title. */
    title: string;
    /** Current revision ID (pass as `requiredRevisionId` for optimistic locking). */
    revisionId: string;
    /** Suggestions view mode applied to this snapshot. */
    suggestionsViewMode: SuggestionsViewMode;
    /** Comments view mode applied to this snapshot. */
    commentsViewMode: CommentsViewMode;
    /** Top-level tabs (each may contain nested `childTabs`). */
    tabs: Tab[];
    /** Comment threads in this document (populated when comments are included). */
    comments: CommentThread[];
    /** Suggestion threads in this document (populated when comments are included). */
    suggestions: SuggestionThread[];
}

// ---------------------------------------------------------------------------
// Write model: Locations, Table coordinates, and Style Patches
// ---------------------------------------------------------------------------

/** An explicit UTF-16 index location inside a segment. */
export interface IndexLocation {
    /** Zero-based UTF-16 index (body content starts at index 1). */
    index: number;
    /** Header, footer, or footnote ID; omit for the main body. */
    segmentId?: string;
    /** Tab ID; omit to target the default tab. */
    tabId?: string;
}

/** End of a body, header, footer, or footnote segment. */
export interface EndOfSegmentLocation {
    /** Always `true` to target the end of the segment. */
    endOfSegment: true;
    /** Header, footer, or footnote ID; omit for the main body. */
    segmentId?: string;
    /** Tab ID; omit to target the default tab. */
    tabId?: string;
}

/** Insertion location: either an explicit UTF-16 index or the end of a segment. */
export type DocLocation = IndexLocation | EndOfSegmentLocation;

/** Coordinates of a single cell inside a table. */
export interface TableCellLocation {
    /** Start location of the table structural element. */
    tableStartLocation: IndexLocation;
    /** Zero-based row index. */
    rowIndex: number;
    /** Zero-based column index. */
    columnIndex: number;
}

/** Rectangular selection of cells inside a table. */
export interface TableRange {
    /** Top-left cell of the selection. */
    tableCellLocation: TableCellLocation;
    /** Number of rows to span (must be >= 1). */
    rowSpan: number;
    /** Number of columns to span (must be >= 1). */
    columnSpan: number;
}

/** Border input for paragraph borders. */
export interface ParagraphBorderInput {
    /** CSS hex color string, e.g. `"#dadce0"`. */
    color?: ColorHex;
    /** Border stroke width in points. */
    widthPt?: number;
    /** Padding between border and text in points. */
    paddingPt?: number;
    /** Line dash style. */
    dashStyle?: DashStyle;
}

/** Border input for table cell borders. */
export interface TableCellBorderInput {
    /** CSS hex color string, e.g. `"#dadce0"`. */
    color?: ColorHex;
    /** Border stroke width in points. */
    widthPt?: number;
    /** Line dash style. */
    dashStyle?: DashStyle;
}

/** Link input for text styles: a URL string or structured `Link` target. */
export type LinkInput = string | Link;

/**
 * Character-level style patch for `updateTextStyle`.
 * Only supplied keys are included in Google's field mask.
 * Pass `null` on a clearable property to reset/remove it.
 */
export interface TextStylePatch {
    /** Bold weight. */
    bold?: boolean;
    /** Italic style. */
    italic?: boolean;
    /** Underline style. */
    underline?: boolean;
    /** Strikethrough style. */
    strikethrough?: boolean;
    /** Small-caps style. */
    smallCaps?: boolean;
    /** Background highlight CSS hex color, or `null` to clear. */
    backgroundColor?: ColorHex | null;
    /** Text foreground CSS hex color, or `null` to clear. */
    foregroundColor?: ColorHex | null;
    /** Font size in points, or `null` to reset. */
    fontSizePt?: number | null;
    /** Font family name (e.g. `"Roboto Mono"`), or `null` to reset. */
    fontFamily?: string | null;
    /** Font weight 100..900 (requires `fontFamily`). */
    fontWeight?: number;
    /** Superscript/subscript baseline offset. */
    baselineOffset?: BaselineOffset;
    /** URL string or structured `Link`, or `null` to remove an existing link. */
    link?: LinkInput | null;
}

/**
 * Paragraph-level style patch for `updateParagraphStyle`.
 * Only supplied keys are included in Google's field mask.
 * Pass `null` on a clearable property to reset/remove it.
 */
export interface ParagraphStylePatch {
    /** Built-in named paragraph style (`NORMAL_TEXT`, `HEADING_1`, etc.). */
    namedStyleType?: NamedStyleType;
    /** Horizontal text alignment. */
    alignment?: Alignment;
    /** Line spacing percentage (100 = single, 115 = 1.15, 200 = double). */
    lineSpacing?: number;
    /** Text direction (`LEFT_TO_RIGHT`, `RIGHT_TO_LEFT`). */
    direction?: ContentDirection;
    /** Spacing collapse mode. */
    spacingMode?: SpacingMode;
    /** Space above paragraph in points. */
    spaceAbovePt?: number;
    /** Space below paragraph in points. */
    spaceBelowPt?: number;
    /** Border between adjacent paragraphs, or `null` to clear. */
    borderBetween?: ParagraphBorderInput | null;
    /** Top border, or `null` to clear. */
    borderTop?: ParagraphBorderInput | null;
    /** Bottom border, or `null` to clear. */
    borderBottom?: ParagraphBorderInput | null;
    /** Left border, or `null` to clear. */
    borderLeft?: ParagraphBorderInput | null;
    /** Right border, or `null` to clear. */
    borderRight?: ParagraphBorderInput | null;
    /** First-line indent in points. */
    indentFirstLinePt?: number;
    /** Start-side indent in points. */
    indentStartPt?: number;
    /** End-side indent in points. */
    indentEndPt?: number;
    /** Keep all lines of the paragraph together on one page. */
    keepLinesTogether?: boolean;
    /** Keep this paragraph attached to the following paragraph. */
    keepWithNext?: boolean;
    /** Enable widow/orphan protection. */
    avoidWidowAndOrphan?: boolean;
    /** Paragraph background shading CSS hex color, or `null` to clear. */
    shadingColor?: ColorHex | null;
    /** Insert a page break before this paragraph. */
    pageBreakBefore?: boolean;
}

/** Section-level style patch for `updateSectionStyle`. */
export interface SectionStylePatch {
    /** Multi-column definitions. */
    columnProperties?: readonly Readonly<SectionColumnProperties>[];
    /** Separator line between columns. */
    columnSeparatorStyle?: ColumnSeparatorStyle;
    /** Section text direction. */
    contentDirection?: ContentDirection;
    /** Top margin in points. */
    marginTopPt?: number;
    /** Bottom margin in points. */
    marginBottomPt?: number;
    /** Right margin in points. */
    marginRightPt?: number;
    /** Left margin in points. */
    marginLeftPt?: number;
    /** Header margin in points. */
    marginHeaderPt?: number;
    /** Footer margin in points. */
    marginFooterPt?: number;
    /** Use distinct first-page header/footer. */
    useFirstPageHeaderFooter?: boolean;
    /** Starting page number, or `null` to continue from previous section. */
    pageNumberStart?: number | null;
    /** Flip page orientation (landscape). */
    flipPageOrientation?: boolean;
}

/** Document-level style patch for `updateDocumentStyle`. */
export interface DocumentStylePatch {
    /** Page background CSS hex color, or `null` to reset. */
    backgroundColor?: ColorHex | null;
    /** Enable distinct first-page header/footer. */
    useFirstPageHeaderFooter?: boolean;
    /** Enable distinct even-page header/footer. */
    useEvenPageHeaderFooter?: boolean;
    /** Starting page number, or `null` to reset. */
    pageNumberStart?: number | null;
    /** Top page margin in points. */
    marginTopPt?: number;
    /** Bottom page margin in points. */
    marginBottomPt?: number;
    /** Right page margin in points. */
    marginRightPt?: number;
    /** Left page margin in points. */
    marginLeftPt?: number;
    /** Page width and height in points. */
    pageSize?: SizePt;
    /** Header margin in points. */
    marginHeaderPt?: number;
    /** Footer margin in points. */
    marginFooterPt?: number;
    /** Enable custom header/footer margins. */
    useCustomHeaderFooterMargins?: boolean;
    /** Flip page orientation (landscape). */
    flipPageOrientation?: boolean;
}

/** Cell-level style patch for `updateTableCellStyle`. */
export interface TableCellStylePatch {
    /** Cell background CSS hex color, or `null` to clear. */
    backgroundColor?: ColorHex | null;
    /** Left border, or `null` to clear. */
    borderLeft?: TableCellBorderInput | null;
    /** Right border, or `null` to clear. */
    borderRight?: TableCellBorderInput | null;
    /** Top border, or `null` to clear. */
    borderTop?: TableCellBorderInput | null;
    /** Bottom border, or `null` to clear. */
    borderBottom?: TableCellBorderInput | null;
    /** Left cell padding in points. */
    paddingLeftPt?: number;
    /** Right cell padding in points. */
    paddingRightPt?: number;
    /** Top cell padding in points. */
    paddingTopPt?: number;
    /** Bottom cell padding in points. */
    paddingBottomPt?: number;
    /** Vertical content alignment inside the cell. */
    contentAlignment?: ContentAlignment;
}

/** Row-level style patch for `updateTableRowStyle`. */
export interface TableRowStylePatch {
    /** Minimum height of the row in points. */
    minRowHeightPt?: number;
    /** Repeat this row as a table header across page breaks. */
    tableHeader?: boolean;
    /** Prevent this row from splitting across page breaks. */
    preventOverflow?: boolean;
}

/** Column-level property patch for `updateTableColumnProperties`. */
export interface TableColumnPropertiesPatch {
    /** Column width sizing mode. */
    widthType?: ColumnWidthType;
    /** Explicit width in points when `widthType` is `FIXED_WIDTH`. */
    widthPt?: number;
}

/** Tab property patch for `updateDocumentTabProperties`. */
export interface TabPropertiesPatch {
    /** New tab title. */
    title?: string;
    /** New zero-based position among sibling tabs. */
    index?: number;
    /** Move under this parent tab ID, or `null` to promote to top-level. */
    parentTabId?: string | null;
    /** Emoji icon for the tab, or `null` to clear. */
    iconEmoji?: string | null;
}

// ---------------------------------------------------------------------------
// Write model: Complete `DocUpdate` discriminated union (all Google Docs Requests)
// ---------------------------------------------------------------------------

/** Insert text at an index or end of segment. */
export interface InsertTextUpdate {
    /** Discriminant: `"insertText"`. */
    kind: "insertText";
    /** Target index or end-of-segment location. */
    location: DocLocation;
    /** Text to insert. */
    text: string;
}

/** Delete content within a UTF-16 range. */
export interface DeleteContentRangeUpdate {
    /** Discriminant: `"deleteContentRange"`. */
    kind: "deleteContentRange";
    /** Non-empty UTF-16 range to delete. */
    range: DocRange;
}

/** Replace all occurrences of `find` with `replace`. */
export interface ReplaceAllTextUpdate {
    /** Discriminant: `"replaceAllText"`. */
    kind: "replaceAllText";
    /** Non-empty text to search for. */
    find: string;
    /** Replacement text. */
    replace: string;
    /** Match letter case (default `false`). */
    matchCase?: boolean;
    /** Restrict replacements to these tab IDs; omit to match across all tabs. */
    tabIds?: readonly string[];
}

/** Update character styling over a range. */
export interface UpdateTextStyleUpdate {
    /** Discriminant: `"updateTextStyle"`. */
    kind: "updateTextStyle";
    /** Non-empty UTF-16 range to style. */
    range: DocRange;
    /** Character style patch; Google's field mask is derived automatically. */
    style: TextStylePatch;
}

/** Update paragraph styling over a range. */
export interface UpdateParagraphStyleUpdate {
    /** Discriminant: `"updateParagraphStyle"`. */
    kind: "updateParagraphStyle";
    /** UTF-16 range overlapping the target paragraphs. */
    range: DocRange;
    /** Paragraph style patch; Google's field mask is derived automatically. */
    style: ParagraphStylePatch;
}

/** Turn paragraphs in a range into a bulleted, numbered, or checklist list. */
export interface CreateParagraphBulletsUpdate {
    /** Discriminant: `"createParagraphBullets"`. */
    kind: "createParagraphBullets";
    /** UTF-16 range covering the target paragraphs. */
    range: DocRange;
    /** Bullet or numbering preset. */
    bulletPreset: BulletGlyphPreset;
}

/** Remove bullets/numbering from paragraphs in a range. */
export interface DeleteParagraphBulletsUpdate {
    /** Discriminant: `"deleteParagraphBullets"`. */
    kind: "deleteParagraphBullets";
    /** UTF-16 range covering the target paragraphs. */
    range: DocRange;
}

/** Update section styling for sections overlapping a range. */
export interface UpdateSectionStyleUpdate {
    /** Discriminant: `"updateSectionStyle"`. */
    kind: "updateSectionStyle";
    /** UTF-16 range overlapping the target section(s). */
    range: DocRange;
    /** Section style patch; Google's field mask is derived automatically. */
    style: SectionStylePatch;
}

/** Update document/tab-level styling. */
export interface UpdateDocumentStyleUpdate {
    /** Discriminant: `"updateDocumentStyle"`. */
    kind: "updateDocumentStyle";
    /** Document style patch; Google's field mask is derived automatically. */
    style: DocumentStylePatch;
    /** Target tab ID; omit for default tab. */
    tabId?: string;
}

/** Insert a page break. */
export interface InsertPageBreakUpdate {
    /** Discriminant: `"insertPageBreak"`. */
    kind: "insertPageBreak";
    /** Target insertion location. */
    location: DocLocation;
}

/** Insert a section break (`CONTINUOUS` or `NEXT_PAGE`). */
export interface InsertSectionBreakUpdate {
    /** Discriminant: `"insertSectionBreak"`. */
    kind: "insertSectionBreak";
    /** Target insertion location. */
    location: DocLocation;
    /** Section break kind. */
    sectionType: SectionType;
}

/** Insert an inline image from a publicly accessible URL. */
export interface InsertInlineImageUpdate {
    /** Discriminant: `"insertInlineImage"`. */
    kind: "insertInlineImage";
    /** Target insertion location. */
    location: DocLocation;
    /** Public HTTP/HTTPS image URL. */
    uri: string;
    /** Optional rendered width in points. */
    widthPt?: number;
    /** Optional rendered height in points. */
    heightPt?: number;
}

/** Replace an existing inline or positioned image by its object ID. */
export interface ReplaceImageUpdate {
    /** Discriminant: `"replaceImage"`. */
    kind: "replaceImage";
    /** Existing inline or positioned object ID. */
    imageObjectId: string;
    /** Public HTTP/HTTPS URL of the replacement image. */
    uri: string;
    /** How the replacement image fits the existing bounds. */
    imageReplaceMethod?: ImageReplaceMethod;
    /** Target tab ID; omit for default tab. */
    tabId?: string;
}

/** Delete a floating positioned object by ID. */
export interface DeletePositionedObjectUpdate {
    /** Discriminant: `"deletePositionedObject"`. */
    kind: "deletePositionedObject";
    /** Positioned object ID to delete. */
    objectId: string;
    /** Target tab ID; omit for default tab. */
    tabId?: string;
}

/** Insert an empty table with `rows` rows and `columns` columns. */
export interface InsertTableUpdate {
    /** Discriminant: `"insertTable"`. */
    kind: "insertTable";
    /** Target insertion location. */
    location: DocLocation;
    /** Number of rows (>= 1). */
    rows: number;
    /** Number of columns (>= 1). */
    columns: number;
}

/** Insert an empty row above or below a reference cell. */
export interface InsertTableRowUpdate {
    /** Discriminant: `"insertTableRow"`. */
    kind: "insertTableRow";
    /** Reference cell inside the table. */
    tableCellLocation: TableCellLocation;
    /** True to insert below the reference row; false to insert above. */
    insertBelow: boolean;
}

/** Insert an empty column left or right of a reference cell. */
export interface InsertTableColumnUpdate {
    /** Discriminant: `"insertTableColumn"`. */
    kind: "insertTableColumn";
    /** Reference cell inside the table. */
    tableCellLocation: TableCellLocation;
    /** True to insert to the right; false to insert to the left. */
    insertRight: boolean;
}

/** Delete the row containing the specified cell. */
export interface DeleteTableRowUpdate {
    /** Discriminant: `"deleteTableRow"`. */
    kind: "deleteTableRow";
    /** Any cell in the row to delete. */
    tableCellLocation: TableCellLocation;
}

/** Delete the column containing the specified cell. */
export interface DeleteTableColumnUpdate {
    /** Discriminant: `"deleteTableColumn"`. */
    kind: "deleteTableColumn";
    /** Any cell in the column to delete. */
    tableCellLocation: TableCellLocation;
}

/**
 * Update styling for cells in a table.
 * Supply either `tableRange` (subset of cells) or `tableStartLocation` (entire table).
 */
export interface UpdateTableCellStyleUpdate {
    /** Discriminant: `"updateTableCellStyle"`. */
    kind: "updateTableCellStyle";
    /** Subset of cells to style (mutually exclusive with `tableStartLocation`). */
    tableRange?: TableRange;
    /** Start location of the table to style all cells (mutually exclusive with `tableRange`). */
    tableStartLocation?: IndexLocation;
    /** Table cell style patch; Google's field mask is derived automatically. */
    style: TableCellStylePatch;
}

/** Update row properties (height, header repeat, prevent overflow) for one or more rows. */
export interface UpdateTableRowStyleUpdate {
    /** Discriminant: `"updateTableRowStyle"`. */
    kind: "updateTableRowStyle";
    /** Start location of the table. */
    tableStartLocation: IndexLocation;
    /** Zero-based row indices; omit or empty to apply to all rows. */
    rowIndices?: readonly number[];
    /** Table row style patch; Google's field mask is derived automatically. */
    style: TableRowStylePatch;
}

/** Update column width properties for one or more columns. */
export interface UpdateTableColumnPropertiesUpdate {
    /** Discriminant: `"updateTableColumnProperties"`. */
    kind: "updateTableColumnProperties";
    /** Start location of the table. */
    tableStartLocation: IndexLocation;
    /** Zero-based column indices; omit or empty to apply to all columns. */
    columnIndices?: readonly number[];
    /** Column property patch; Google's field mask is derived automatically. */
    properties: TableColumnPropertiesPatch;
}

/** Merge a rectangular range of table cells. */
export interface MergeTableCellsUpdate {
    /** Discriminant: `"mergeTableCells"`. */
    kind: "mergeTableCells";
    /** Rectangular range of cells to merge. */
    tableRange: TableRange;
}

/** Unmerge previously merged table cells in a range. */
export interface UnmergeTableCellsUpdate {
    /** Discriminant: `"unmergeTableCells"`. */
    kind: "unmergeTableCells";
    /** Rectangular range of cells to unmerge. */
    tableRange: TableRange;
}

/** Pin header rows at the top of a table (0 unpins all rows). */
export interface PinTableHeaderRowsUpdate {
    /** Discriminant: `"pinTableHeaderRows"`. */
    kind: "pinTableHeaderRows";
    /** Start location of the table. */
    tableStartLocation: IndexLocation;
    /** Number of top rows to pin (0 unpins all). */
    pinnedHeaderRowsCount: number;
}

/** Create a header for the document or a specific section. */
export interface CreateHeaderUpdate {
    /** Discriminant: `"createHeader"`. */
    kind: "createHeader";
    /** Header slot type (defaults to `"DEFAULT"`). */
    type?: "DEFAULT";
    /** Section break location for section-specific headers; omit for document default. */
    sectionBreakLocation?: IndexLocation;
}

/** Delete a header by ID. */
export interface DeleteHeaderUpdate {
    /** Discriminant: `"deleteHeader"`. */
    kind: "deleteHeader";
    /** Header segment ID to delete. */
    headerId: string;
    /** Target tab ID; omit for default tab. */
    tabId?: string;
}

/** Create a footer for the document or a specific section. */
export interface CreateFooterUpdate {
    /** Discriminant: `"createFooter"`. */
    kind: "createFooter";
    /** Footer slot type (defaults to `"DEFAULT"`). */
    type?: "DEFAULT";
    /** Section break location for section-specific footers; omit for document default. */
    sectionBreakLocation?: IndexLocation;
}

/** Delete a footer by ID. */
export interface DeleteFooterUpdate {
    /** Discriminant: `"deleteFooter"`. */
    kind: "deleteFooter";
    /** Footer segment ID to delete. */
    footerId: string;
    /** Target tab ID; omit for default tab. */
    tabId?: string;
}

/** Create a footnote and insert its inline reference at `location`. */
export interface CreateFootnoteUpdate {
    /** Discriminant: `"createFootnote"`. */
    kind: "createFootnote";
    /** Location where the footnote reference marker is inserted. */
    location: DocLocation;
}

/** Create a named range over `range`. */
export interface CreateNamedRangeUpdate {
    /** Discriminant: `"createNamedRange"`. */
    kind: "createNamedRange";
    /** Logical name for the range. */
    name: string;
    /** Non-empty UTF-16 range to name. */
    range: DocRange;
}

/** Delete a named range by `namedRangeId` or all matching ranges by `name`. */
export interface DeleteNamedRangeUpdate {
    /** Discriminant: `"deleteNamedRange"`. */
    kind: "deleteNamedRange";
    /** Specific named range ID (mutually exclusive with `name`). */
    namedRangeId?: string;
    /** Name matching all ranges to delete (mutually exclusive with `namedRangeId`). */
    name?: string;
    /** Restrict deletion to these tab IDs (pass the owning tab ID in multi-tab documents). */
    tabIds?: readonly string[];
}

/** Replace the content of a named range by `namedRangeId` or `namedRangeName`. */
export interface ReplaceNamedRangeContentUpdate {
    /** Discriminant: `"replaceNamedRangeContent"`. */
    kind: "replaceNamedRangeContent";
    /** Specific named range ID (mutually exclusive with `namedRangeName`). */
    namedRangeId?: string;
    /** Name matching ranges to replace (mutually exclusive with `namedRangeId`). */
    namedRangeName?: string;
    /** Replacement plain text. */
    text: string;
    /** Restrict replacement to these tab IDs (pass the owning tab ID in multi-tab documents). */
    tabIds?: readonly string[];
}

/** Insert a date smart chip. */
export interface InsertDateUpdate {
    /** Discriminant: `"insertDate"`. */
    kind: "insertDate";
    /** Target insertion location. */
    location: DocLocation;
    /** RFC 3339 timestamp, e.g. `"2026-11-30T15:00:00Z"`. */
    timestamp: string;
    /** Display date format. */
    dateFormat: DateFormat;
    /** Optional display time format. */
    timeFormat?: TimeFormat;
    /** Optional IANA time zone ID, e.g. `"America/New_York"`. */
    timeZoneId?: string;
    /** Optional BCP-47 locale, e.g. `"en"`. */
    locale?: string;
}

/** Insert a person @-mention smart chip. */
export interface InsertPersonUpdate {
    /** Discriminant: `"insertPerson"`. */
    kind: "insertPerson";
    /** Target insertion location. */
    location: DocLocation;
    /** Email address of the mentioned person. */
    email: string;
}

/** Add a new tab to the document. */
export interface AddDocumentTabUpdate {
    /** Discriminant: `"addDocumentTab"`. */
    kind: "addDocumentTab";
    /** Title for the new tab. */
    title: string;
    /** Optional zero-based insertion index among sibling tabs. */
    index?: number;
    /** Optional parent tab ID to create a nested child tab. */
    parentTabId?: string;
    /** Optional emoji icon for the tab. */
    iconEmoji?: string;
}

/** Delete a tab (and its child tabs) by ID. */
export interface DeleteTabUpdate {
    /** Discriminant: `"deleteTab"`. */
    kind: "deleteTab";
    /** ID of the tab to delete. */
    tabId: string;
}

/** Update properties (title, position, parent, icon) of an existing tab. */
export interface UpdateDocumentTabPropertiesUpdate {
    /** Discriminant: `"updateDocumentTabProperties"`. */
    kind: "updateDocumentTabProperties";
    /** ID of the tab to update. */
    tabId: string;
    /** Tab property patch; Google's field mask is derived automatically. */
    properties: TabPropertiesPatch;
}

/** Insert a native range-anchored comment thread on a Google Doc. */
export interface InsertCommentUpdate {
    /** Discriminant: `"insertComment"`. */
    kind: "insertComment";
    /** UTF-16 range in the document to anchor and highlight this comment on. */
    range: DocRange;
    /** Plain-text comment body (non-empty, at most 2048 UTF-8 bytes). */
    content: string;
    /** Optional email address to assign this comment thread to (at most 2048 UTF-8 bytes). */
    assigneeEmailAddress?: string;
}

/** Add a reply post to an existing comment or suggestion thread (optionally resolving/reopening). */
export interface AddCommentReplyUpdate {
    /** Discriminant: `"addCommentReply"`. */
    kind: "addCommentReply";
    /** Target comment thread ID; specify exactly one of `commentId` or `suggestionId`. */
    commentId?: string;
    /** Target suggestion thread ID; specify exactly one of `commentId` or `suggestionId`. */
    suggestionId?: string;
    /** Reply plain-text body (required unless `commentAction` is `"RESOLVE"` or `"REOPEN"`; at most 2048 UTF-8 bytes). */
    content?: string;
    /** Optional thread state transition (`"RESOLVE"` or `"REOPEN"`; only valid on comment threads, not suggestion threads). */
    commentAction?: CommentAction;
    /** Optional email address to reassign the comment thread to (only for assigned comment threads; cannot be combined with `commentAction`). */
    assigneeEmail?: string;
}

/** Update the text content of an existing comment or suggestion post authored by the caller. */
export interface UpdateCommentPostUpdate {
    /** Discriminant: `"updateCommentPost"`. */
    kind: "updateCommentPost";
    /** Target comment thread ID; specify exactly one of `commentId` or `suggestionId`. */
    commentId?: string;
    /** Target suggestion thread ID; specify exactly one of `commentId` or `suggestionId`. */
    suggestionId?: string;
    /** ID of the post to update. */
    postId: string;
    /** Replacement plain-text content (non-empty, at most 2048 UTF-8 bytes). */
    content: string;
}

/** Delete an entire comment thread authored by the caller. */
export interface DeleteCommentUpdate {
    /** Discriminant: `"deleteComment"`. */
    kind: "deleteComment";
    /** ID of the comment thread to delete. */
    commentId: string;
}

/** Delete a reply post authored by the caller from a comment or suggestion thread. */
export interface DeleteCommentReplyUpdate {
    /** Discriminant: `"deleteCommentReply"`. */
    kind: "deleteCommentReply";
    /** Target comment thread ID; specify exactly one of `commentId` or `suggestionId`. */
    commentId?: string;
    /** Target suggestion thread ID; specify exactly one of `commentId` or `suggestionId`. */
    suggestionId?: string;
    /** ID of the reply post to delete. */
    postId: string;
}

/** Accept a suggested edit (requires edit access). */
export interface AcceptSuggestionUpdate {
    /** Discriminant: `"acceptSuggestion"`. */
    kind: "acceptSuggestion";
    /** ID of the suggestion thread to accept. */
    suggestionId: string;
}

/** Reject a suggested edit (requires edit access or being the suggestion author). */
export interface RejectSuggestionUpdate {
    /** Discriminant: `"rejectSuggestion"`. */
    kind: "rejectSuggestion";
    /** ID of the suggestion thread to reject. */
    suggestionId: string;
}

/** Delete a suggested edit authored by the caller. */
export interface DeleteSuggestionUpdate {
    /** Discriminant: `"deleteSuggestion"`. */
    kind: "deleteSuggestion";
    /** ID of the suggestion thread to delete. */
    suggestionId: string;
}

/**
 * Discriminated union of every mutation supported by Google Docs `batchUpdate`.
 * Style patches derive Google's `fields` mask automatically.
 */
export type DocUpdate =
    | InsertTextUpdate
    | DeleteContentRangeUpdate
    | ReplaceAllTextUpdate
    | UpdateTextStyleUpdate
    | UpdateParagraphStyleUpdate
    | CreateParagraphBulletsUpdate
    | DeleteParagraphBulletsUpdate
    | UpdateSectionStyleUpdate
    | UpdateDocumentStyleUpdate
    | InsertPageBreakUpdate
    | InsertSectionBreakUpdate
    | InsertInlineImageUpdate
    | ReplaceImageUpdate
    | DeletePositionedObjectUpdate
    | InsertTableUpdate
    | InsertTableRowUpdate
    | InsertTableColumnUpdate
    | DeleteTableRowUpdate
    | DeleteTableColumnUpdate
    | UpdateTableCellStyleUpdate
    | UpdateTableRowStyleUpdate
    | UpdateTableColumnPropertiesUpdate
    | MergeTableCellsUpdate
    | UnmergeTableCellsUpdate
    | PinTableHeaderRowsUpdate
    | CreateHeaderUpdate
    | DeleteHeaderUpdate
    | CreateFooterUpdate
    | DeleteFooterUpdate
    | CreateFootnoteUpdate
    | CreateNamedRangeUpdate
    | DeleteNamedRangeUpdate
    | ReplaceNamedRangeContentUpdate
    | InsertDateUpdate
    | InsertPersonUpdate
    | AddDocumentTabUpdate
    | DeleteTabUpdate
    | UpdateDocumentTabPropertiesUpdate
    | InsertCommentUpdate
    | AddCommentReplyUpdate
    | UpdateCommentPostUpdate
    | DeleteCommentUpdate
    | DeleteCommentReplyUpdate
    | AcceptSuggestionUpdate
    | RejectSuggestionUpdate
    | DeleteSuggestionUpdate;

// ---------------------------------------------------------------------------
// Write replies & batch results
// ---------------------------------------------------------------------------

/** Suggestions affected by one request in a `batchUpdate`. */
export interface SuggestionResponse {
    /** Suggestion IDs created by this request. */
    createdSuggestionIds: string[];
    /** Suggestion IDs deleted by this request. */
    deletedSuggestionIds: string[];
    /** Suggestion IDs accepted by this request. */
    acceptedSuggestionIds: string[];
    /** Suggestion IDs rejected by this request. */
    rejectedSuggestionIds: string[];
    /** Suggestion IDs whose summaries were updated by this request. */
    updatedSummarySuggestionIds: string[];
}

/** Typed reply for one entry in `batchUpdate`'s `replies` array. */
export type UpdateReply =
    | { kind: "empty" }
    | { kind: "replaceAllText"; occurrencesChanged: number }
    | { kind: "createNamedRange"; namedRangeId: string }
    | { kind: "insertInlineImage"; objectId: string }
    | { kind: "createHeader"; headerId: string }
    | { kind: "createFooter"; footerId: string }
    | { kind: "createFootnote"; footnoteId: string }
    | { kind: "addDocumentTab"; tabProperties: TabProperties }
    | { kind: "insertComment"; commentThread: CommentThread }
    | { kind: "addCommentReply"; post: CommentPost };

/** Result returned by `batchUpdate`. */
export interface BatchUpdateResult {
    /** Document ID that was updated. */
    documentId: string;
    /** New revision ID after the batch was applied; empty if omitted by the API. */
    revisionId: string;
    /** One typed reply per request sent, in the same order. */
    replies: UpdateReply[];
    /** Status of comment updates applied in the batch, if reported by the API. */
    commentUpdateState?: CommentUpdateState;
    /** Per-request suggestion ID changes reported by the API. */
    suggestionResponses: SuggestionResponse[];
}

// ---------------------------------------------------------------------------
// High-level structured content blocks (zero UTF-16 index math)
// ---------------------------------------------------------------------------

/** One styled text span inside a paragraph, heading, list item, or table cell. */
export interface TextSpan {
    /** Text content of this span. */
    text: string;
    /** Bold weight. */
    bold?: boolean;
    /** Italic style. */
    italic?: boolean;
    /** Underline style. */
    underline?: boolean;
    /** Strikethrough style. */
    strikethrough?: boolean;
    /** Render as inline monospace code (`Roboto Mono` with subtle gray shading). */
    code?: boolean;
    /** URL string or structured `Link` target. */
    link?: LinkInput;
    /** Text foreground CSS hex color, e.g. `"#1a73e8"`. */
    foregroundColor?: ColorHex;
    /** Highlight background CSS hex color, e.g. `"#fef7e0"`. */
    backgroundColor?: ColorHex;
    /** Font size in points. */
    fontSizePt?: number;
    /** Font family name. */
    fontFamily?: string;
}

/** Plain text or a sequence of styled text spans. */
export type InlineContent = string | readonly Readonly<TextSpan>[];

/** One item in a bulleted, numbered, or checklist block. */
export interface ListItem {
    /** Plain text or styled spans for this list item. */
    content: InlineContent;
    /** Zero-based nesting level (0 = top-level, 1 = nested once, up to 8). */
    nestingLevel?: number;
    /** Optional nested child items (sugar for incrementing `nestingLevel`). */
    children?: readonly ListItem[];
}

/** Heading block (`HEADING_1` through `HEADING_6`). */
export interface HeadingBlock {
    /** Discriminant: `"heading"`. */
    kind: "heading";
    /** Heading level 1 through 6. */
    level: 1 | 2 | 3 | 4 | 5 | 6;
    /** Heading text or styled spans. */
    content: InlineContent;
    /** Optional additional paragraph styling. */
    style?: ParagraphStylePatch;
}

/** Document title block (`TITLE`). */
export interface TitleBlock {
    /** Discriminant: `"title"`. */
    kind: "title";
    /** Title text or styled spans. */
    content: InlineContent;
    /** Optional additional paragraph styling. */
    style?: ParagraphStylePatch;
}

/** Document subtitle block (`SUBTITLE`). */
export interface SubtitleBlock {
    /** Discriminant: `"subtitle"`. */
    kind: "subtitle";
    /** Subtitle text or styled spans. */
    content: InlineContent;
    /** Optional additional paragraph styling. */
    style?: ParagraphStylePatch;
}

/** Normal text paragraph block. */
export interface ParagraphBlock {
    /** Discriminant: `"paragraph"`. */
    kind: "paragraph";
    /** Paragraph text or styled spans. */
    content: InlineContent;
    /** Optional paragraph styling. */
    style?: ParagraphStylePatch;
}

/** Bulleted list block. */
export interface BulletListBlock {
    /** Discriminant: `"bulletList"`. */
    kind: "bulletList";
    /** Ordered list items (may include nested `children`). */
    items: readonly Readonly<ListItem>[];
    /** Bullet glyph preset (defaults to `BULLET_DISC_CIRCLE_SQUARE`). */
    preset?: BulletGlyphPreset;
}

/** Numbered list block. */
export interface NumberedListBlock {
    /** Discriminant: `"numberedList"`. */
    kind: "numberedList";
    /** Ordered list items (may include nested `children`). */
    items: readonly Readonly<ListItem>[];
    /** Numbering preset (defaults to `NUMBERED_DECIMAL_ALPHA_ROMAN`). */
    preset?: BulletGlyphPreset;
}

/** Interactive checklist block (`BULLET_CHECKBOX`). */
export interface ChecklistBlock {
    /** Discriminant: `"checklist"`. */
    kind: "checklist";
    /** Ordered checklist items (may include nested `children`). */
    items: readonly Readonly<ListItem>[];
}

/** Table block with optional bold/shaded header row and arbitrary body rows. */
export interface TableBlock {
    /** Discriminant: `"table"`. */
    kind: "table";
    /** Optional header row cells (rendered bold with header shading). */
    headers?: readonly InlineContent[];
    /** Body rows; every row must have the same column count. */
    rows: readonly (readonly InlineContent[])[];
    /** Background CSS hex color applied to the header row (defaults to `#f1f3f4` when `headers` is set). */
    headerBackground?: ColorHex;
    /** Pin the header row when `headers` is set (default `true`). */
    pinHeaderRow?: boolean;
}

/** Inline image block from a publicly accessible URL. */
export interface ImageBlock {
    /** Discriminant: `"image"`. */
    kind: "image";
    /** Public HTTP/HTTPS image URL. */
    uri: string;
    /** Optional rendered width in points. */
    widthPt?: number;
    /** Optional rendered height in points. */
    heightPt?: number;
}

/** Page break block. */
export interface PageBreakBlock {
    /** Discriminant: `"pageBreak"`. */
    kind: "pageBreak";
}

/** Section break block (`CONTINUOUS` or `NEXT_PAGE`). */
export interface SectionBreakBlock {
    /** Discriminant: `"sectionBreak"`. */
    kind: "sectionBreak";
    /** Section break kind (defaults to `"NEXT_PAGE"`). */
    sectionType?: SectionType;
}

/** High-level typed content block for `createDocument`, `appendBlocks`, and `insertBlocks`. */
export type DocBlock =
    | HeadingBlock
    | TitleBlock
    | SubtitleBlock
    | ParagraphBlock
    | BulletListBlock
    | NumberedListBlock
    | ChecklistBlock
    | TableBlock
    | ImageBlock
    | PageBreakBlock
    | SectionBreakBlock;

/** One find-and-replace rule for `replaceAllText`. */
export interface TextReplacement {
    /** Non-empty text to search for. */
    find: string;
    /** Replacement text. */
    replace: string;
    /** Match letter case (default `false`). */
    matchCase?: boolean;
    /** Optional tab IDs restricting where this rule applies. */
    tabIds?: readonly string[];
}

/** Result returned by `appendBlocks` and `insertBlocks`. */
export interface WriteBlocksResult {
    /** Document ID that was updated. */
    documentId: string;
    /** Final revision ID after all batches finished. */
    revisionId: string;
    /** Number of `batchUpdate` requests submitted across batches. */
    requestsSent: number;
}

/** Result returned by `replaceAllText`. */
export interface ReplaceTextResult {
    /** Document ID that was updated. */
    documentId: string;
    /** Updated revision ID. */
    revisionId: string;
    /** Total number of replacements across all rules. */
    totalOccurrencesChanged: number;
    /** Occurrences changed for each input rule, in order. */
    occurrencesByRule: number[];
}

// ---------------------------------------------------------------------------
// Operation options
// ---------------------------------------------------------------------------

/** Options for `getDocument`. */
export interface GetDocumentOptions {
    /** How suggested edits are represented (default `DEFAULT_FOR_CURRENT_ACCESS`; automatically `SUGGESTIONS_INLINE` when comments are requested). */
    suggestionsViewMode?: SuggestionsViewMode;
    /**
     * How comment and suggestion threads are returned (default `COMMENTS_VIEW_MODE_OMITTED`).
     * Passing `COMMENTS_VIEW_MODE_INCLUDED` automatically sets `suggestionsViewMode: "SUGGESTIONS_INLINE"` when omitted.
     */
    commentsViewMode?: CommentsViewMode;
    /** Shorthand for `commentsViewMode: "COMMENTS_VIEW_MODE_INCLUDED"` (and `suggestionsViewMode: "SUGGESTIONS_INLINE"`). */
    includeComments?: boolean;
}

/** Options for `createDocument`. */
export interface CreateDocumentOptions {
    /** Optional initial structured blocks to write into the new document immediately. */
    blocks?: readonly Readonly<DocBlock>[];
}

/** Optimistic concurrency control, write mode, and default tab targeting for `batchUpdate`. */
export interface BatchUpdateOptions {
    /** Default tab ID applied to updates in this batch that omit `tabId`. */
    tabId?: string;
    /** Fail the request if the document's current revision does not match this ID. */
    requiredRevisionId?: string;
    /** Apply the changes against this target revision ID. */
    targetRevisionId?: string;
    /** Apply updates as direct `"EDIT"` changes (default) or as reviewable `"SUGGEST"` suggestions. */
    writeMode?: WriteMode;
}

/** Optional concurrency control for comment mutation helpers. */
export interface CommentMutationOptions {
    /** Fail the request if the document's current revision does not match this ID. */
    requiredRevisionId?: string;
    /** Apply the changes against this target revision ID. */
    targetRevisionId?: string;
}

/** Options for `addComment`. */
export interface AddCommentOptions extends CommentMutationOptions {
    /** Optional email address to assign this comment thread to (at most 2048 UTF-8 bytes). */
    assigneeEmailAddress?: string;
}

/** Input for `replyToComment`. */
export interface ReplyToCommentInput {
    /** Reply plain-text body (required unless `commentAction` is `"RESOLVE"` or `"REOPEN"`; at most 2048 UTF-8 bytes). */
    content?: string;
    /** Optional thread state transition (`"RESOLVE"` or `"REOPEN"`). */
    commentAction?: CommentAction;
    /** Optional email address to reassign the comment thread to (only for assigned comment threads; cannot be combined with `commentAction`). */
    assigneeEmail?: string;
}

/** Options for `appendBlocks` and `insertBlocks`. */
export interface WriteBlocksOptions {
    /** Target tab ID; defaults to the first tab. */
    tabId?: string;
    /** Fail if the document's current revision does not match this ID. */
    requiredRevisionId?: string;
}

/** Options for `replaceAllText`. */
export interface ReplaceAllTextOptions {
    /** Default tab IDs applied to rules that omit `tabIds`. */
    tabIds?: readonly string[];
    /** Fail if the document's current revision does not match this ID. */
    requiredRevisionId?: string;
}

// ---------------------------------------------------------------------------
// Pure reading / inspection helper types
// ---------------------------------------------------------------------------

/** Tab filter options shared by `toMarkdown` and `extractTables`. */
export interface TabFilterOptions {
    /** Restrict output to this tab ID or exact title; omit for all tabs. */
    tabId?: string;
}

/** Options for `toPlainText`. */
export interface PlainTextOptions {
    /** Render only this tab ID or exact title; omit to render all tabs. */
    tabId?: string;
    /** Include headers and footers in `toPlainText` (default `false`). */
    includeHeadersFooters?: boolean;
}

/** Options for `findText`. */
export interface FindTextOptions {
    /** Search only this tab ID or exact title; omit to search all tabs. */
    tabId?: string;
    /** Case-sensitive search (default `true`). */
    matchCase?: boolean;
    /** Also search headers, footers, and footnotes (default `false`). */
    includeHeadersFooters?: boolean;
}

/** A matched text range ready to feed directly into `batchUpdate`. */
export interface TextMatch {
    /** Exact matched substring as stored in the document. */
    text: string;
    /** Inclusive UTF-16 start index. */
    startIndex: number;
    /** Exclusive UTF-16 end index. */
    endIndex: number;
    /** Tab ID containing this match. */
    tabId: string;
    /** Header, footer, or footnote ID; empty string for the main body. */
    segmentId: string;
}

/** One cell from `extractTables`, with both plain text and exact UTF-16 range. */
export interface ExtractedTableCell {
    /** Trimmed plain text inside the cell. */
    text: string;
    /** Inclusive UTF-16 start index of the cell. */
    startIndex: number;
    /** Exclusive UTF-16 end index of the cell. */
    endIndex: number;
    /** Index where text inside the cell's first paragraph starts (ready for `insertText`). */
    contentStartIndex: number;
    /** Number of rows spanned by this cell. */
    rowSpan: number;
    /** Number of columns spanned by this cell. */
    columnSpan: number;
}

/** A table extracted by `extractTables`, with its document location and cells. */
export interface ExtractedTable {
    /** Inclusive UTF-16 start index of the table. */
    startIndex: number;
    /** Exclusive UTF-16 end index of the table. */
    endIndex: number;
    /** Tab ID containing this table. */
    tabId: string;
    /** Number of rows. */
    rows: number;
    /** Number of columns. */
    columns: number;
    /** 2D array of cells indexed `[row][column]`. */
    cells: ExtractedTableCell[][];
}
