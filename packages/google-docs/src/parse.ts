import {
    BatchUpdateResult,
    Body,
    Bullet,
    ColorHex,
    CommentAction,
    CommentAnchor,
    CommentPost,
    CommentsViewMode,
    CommentThread,
    CommentThreadStatus,
    CommentUpdateState,
    DocRange,
    Document,
    DocumentSegment,
    DocumentStyle,
    DocumentTab,
    EmbeddedObject,
    InlineObject,
    Link,
    List,
    NamedRange,
    NamedStyle,
    NestingLevel,
    Paragraph,
    ParagraphBlockElement,
    ParagraphBorder,
    ParagraphElement,
    ParagraphElementContent,
    ParagraphStyle,
    PostAuthor,
    PositionedObject,
    SectionBreak,
    SectionColumnProperties,
    SectionStyle,
    SizePt,
    StructuralElement,
    SuggestionAction,
    SuggestionResponse,
    SuggestionsViewMode,
    SuggestionThread,
    SuggestionThreadStatus,
    Tab,
    TabProperties,
    TabStop,
    Table,
    TableCell,
    TableCellBorder,
    TableCellStyle,
    TableColumnProperties,
    TableOfContents,
    TableOfContentsEntry,
    TableRow,
    TableRowStyle,
    TableStyle,
    TextStyle,
    UpdateReply,
    WeightedFontFamily,
} from "./types";
import { populateCommentRanges } from "./helpers";

// ---------------------------------------------------------------------------
// Public entry points (helpers below callers)
// ---------------------------------------------------------------------------

// Parse a Google Docs `Document` JSON payload into the typed `Document` model.
export function parseDocument(raw: unknown): Document {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const tabs: Tab[] = [];
    for (const rawTab of arrayAt(rec, "tabs")) {
        const parsed = parseTab(rawTab);
        if (parsed !== null) tabs.push(parsed);
    }
    // `documents.create` returns legacy top-level fields without `tabs`; wrap them as the sole tab.
    if (tabs.length === 0 && (rec["body"] !== undefined || rec["documentStyle"] !== undefined)) {
        tabs.push({
            tabProperties: { tabId: "", title: "", index: 0, nestingLevel: 0 },
            documentTab: parseDocumentTab(rec),
            childTabs: [],
        });
    }
    const mode = strAt(rec, "suggestionsViewMode");
    const suggestionsViewMode: SuggestionsViewMode =
        mode === "SUGGESTIONS_INLINE"
            || mode === "PREVIEW_SUGGESTIONS_ACCEPTED"
            || mode === "PREVIEW_WITHOUT_SUGGESTIONS"
            ? mode
            : "DEFAULT_FOR_CURRENT_ACCESS";
    const cMode = strAt(rec, "commentsViewMode");
    const commentsViewMode: CommentsViewMode =
        cMode === "COMMENTS_VIEW_MODE_INCLUDED"
            || cMode === "COMMENTS_VIEW_MODE_DEFAULT_FOR_CURRENT_ACCESS"
            ? cMode
            : "COMMENTS_VIEW_MODE_OMITTED";
    const comments: CommentThread[] = [];
    for (const rawComment of arrayAt(rec, "comments")) {
        const parsed = parseCommentThread(rawComment);
        if (parsed !== null) comments.push(parsed);
    }
    populateCommentRanges(tabs, comments);
    const suggestions: SuggestionThread[] = [];
    for (const rawSuggestion of arrayAt(rec, "suggestions")) {
        const parsed = parseSuggestionThread(rawSuggestion);
        if (parsed !== null) suggestions.push(parsed);
    }
    return {
        documentId: strOr(rec, "documentId", ""),
        title: strOr(rec, "title", ""),
        revisionId: strOr(rec, "revisionId", ""),
        suggestionsViewMode: suggestionsViewMode,
        commentsViewMode: commentsViewMode,
        tabs: tabs,
        comments: comments,
        suggestions: suggestions,
    };
}

// Parse a `BatchUpdateDocumentResponse` JSON payload.
export function parseBatchUpdateResult(raw: unknown): BatchUpdateResult {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const writeControl = recordAt(rec, "writeControl");
    const replies: UpdateReply[] = [];
    for (const item of arrayAt(rec, "replies")) {
        replies.push(parseReply(item));
    }
    const commentUpdateState = parseCommentUpdateState(strAt(rec, "commentUpdateState"));
    const suggestionResponses: SuggestionResponse[] = [];
    for (const item of arrayAt(rec, "suggestionResponses")) {
        suggestionResponses.push(parseSuggestionResponse(item));
    }
    return {
        documentId: strOr(rec, "documentId", ""),
        revisionId: writeControl !== null ? strOr(writeControl, "requiredRevisionId", "") : "",
        replies: replies,
        commentUpdateState: commentUpdateState,
        suggestionResponses: suggestionResponses,
    };
}

// ---------------------------------------------------------------------------
// Safe JSON accessors
// ---------------------------------------------------------------------------

function asRecord(raw: unknown): Record<string, unknown> | null {
    if (raw === null || raw === undefined || typeof raw !== "object" || Array.isArray(raw)) return null;
    return raw as Record<string, unknown>;
}

function recordAt(raw: Record<string, unknown>, key: string): Record<string, unknown> | null {
    return asRecord(raw[key]);
}

function arrayAt(raw: Record<string, unknown>, key: string): unknown[] {
    const value = raw[key];
    return Array.isArray(value) ? value : [];
}

function strAt(raw: Record<string, unknown>, key: string): string | undefined {
    const value = raw[key];
    return typeof value === "string" ? value : undefined;
}

function strOr(raw: Record<string, unknown>, key: string, fallback: string): string {
    const value = raw[key];
    return typeof value === "string" ? value : fallback;
}

function numAt(raw: Record<string, unknown>, key: string): number | undefined {
    const value = raw[key];
    return typeof value === "number" ? value : undefined;
}

function numOr(raw: Record<string, unknown>, key: string, fallback: number): number {
    const value = raw[key];
    return typeof value === "number" ? value : fallback;
}

function boolAt(raw: Record<string, unknown>, key: string): boolean | undefined {
    const value = raw[key];
    return typeof value === "boolean" ? value : undefined;
}

function stringsAt(raw: Record<string, unknown>, key: string): string[] {
    const out: string[] = [];
    for (const item of arrayAt(raw, key)) {
        if (typeof item === "string") out.push(item);
    }
    return out;
}

// ---------------------------------------------------------------------------
// Primitives: Dimensions, Colors, Links, Borders
// ---------------------------------------------------------------------------

function parseDimensionPt(raw: unknown): number | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const magnitude = numAt(rec, "magnitude");
    if (magnitude !== undefined) return magnitude;
    // Proto3 omits default 0 magnitude, serializing 0pt as `{ "unit": "PT" }`.
    if (typeof rec["unit"] === "string") return 0;
    return undefined;
}

function parseSizePt(raw: unknown): SizePt | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const widthPt = parseDimensionPt(rec["width"]);
    const heightPt = parseDimensionPt(rec["height"]);
    if (widthPt === undefined && heightPt === undefined) return undefined;
    return { widthPt: widthPt, heightPt: heightPt };
}

function clampUnit(n: number): number {
    if (n < 0) return 0;
    if (n > 1) return 1;
    return n;
}

function byteHex(channel: number): string {
    const value = Math.round(clampUnit(channel) * 255);
    const hex = value.toString(16);
    return hex.length === 1 ? "0" + hex : hex;
}

function parseColorHex(raw: unknown): ColorHex | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    // Unwrap OptionalColor ({ color: { rgbColor } }) or Background ({ color: { color: { rgbColor } } }).
    let rgb = rec;
    const outerColor = recordAt(rgb, "color");
    if (outerColor !== null) rgb = outerColor;
    const innerColor = recordAt(rgb, "color");
    if (innerColor !== null) rgb = innerColor;
    const rgbRec = recordAt(rgb, "rgbColor");
    if (rgbRec === null) return undefined;
    // Google omits zero channels in rgbColor (e.g. `{}` means black `#000000`).
    const red = clampUnit(numOr(rgbRec, "red", 0));
    const green = clampUnit(numOr(rgbRec, "green", 0));
    const blue = clampUnit(numOr(rgbRec, "blue", 0));
    return "#" + byteHex(red) + byteHex(green) + byteHex(blue);
}

function parseLink(raw: unknown): Link | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const url = strAt(rec, "url");
    if (url !== undefined) return { kind: "url", url: url };
    const bookmark = recordAt(rec, "bookmark");
    if (bookmark !== null) {
        return {
            kind: "bookmark",
            bookmarkId: strOr(bookmark, "id", ""),
            tabId: strAt(bookmark, "tabId"),
        };
    }
    const bookmarkId = strAt(rec, "bookmarkId");
    if (bookmarkId !== undefined) return { kind: "bookmark", bookmarkId: bookmarkId };
    const heading = recordAt(rec, "heading");
    if (heading !== null) {
        return {
            kind: "heading",
            headingId: strOr(heading, "id", ""),
            tabId: strAt(heading, "tabId"),
        };
    }
    const headingId = strAt(rec, "headingId");
    if (headingId !== undefined) return { kind: "heading", headingId: headingId };
    const tabId = strAt(rec, "tabId");
    if (tabId !== undefined) return { kind: "tab", tabId: tabId };
    return undefined;
}

function parseWeightedFontFamily(raw: unknown): WeightedFontFamily | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const fontFamily = strAt(rec, "fontFamily");
    if (fontFamily === undefined) return undefined;
    return {
        fontFamily: fontFamily,
        weight: numAt(rec, "weight"),
    };
}

function parseParagraphBorder(raw: unknown): ParagraphBorder | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const color = parseColorHex(rec["color"]);
    const widthPt = parseDimensionPt(rec["width"]);
    const paddingPt = parseDimensionPt(rec["padding"]);
    const dashStyle = strAt(rec, "dashStyle");
    if (color === undefined && widthPt === undefined && paddingPt === undefined && dashStyle === undefined) {
        return undefined;
    }
    return { color: color, widthPt: widthPt, paddingPt: paddingPt, dashStyle: dashStyle };
}

function parseTableCellBorder(raw: unknown): TableCellBorder | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const color = parseColorHex(rec["color"]);
    const widthPt = parseDimensionPt(rec["width"]);
    const dashStyle = strAt(rec, "dashStyle");
    if (color === undefined && widthPt === undefined && dashStyle === undefined) return undefined;
    return { color: color, widthPt: widthPt, dashStyle: dashStyle };
}

function parseTabStops(raw: unknown): TabStop[] | undefined {
    if (!Array.isArray(raw)) return undefined;
    const out: TabStop[] = [];
    for (const item of raw) {
        const rec = asRecord(item);
        if (rec === null) continue;
        out.push({
            offsetPt: parseDimensionPt(rec["offset"]) ?? 0,
            alignment: strOr(rec, "alignment", "TAB_STOP_ALIGNMENT_UNSPECIFIED"),
        });
    }
    return out;
}

// ---------------------------------------------------------------------------
// Styles
// ---------------------------------------------------------------------------

function parseTextStyle(raw: unknown): TextStyle {
    const rec = asRecord(raw);
    if (rec === null) return {};
    const out: TextStyle = {};
    const bold = boolAt(rec, "bold");
    if (bold !== undefined) out.bold = bold;
    const italic = boolAt(rec, "italic");
    if (italic !== undefined) out.italic = italic;
    const underline = boolAt(rec, "underline");
    if (underline !== undefined) out.underline = underline;
    const strikethrough = boolAt(rec, "strikethrough");
    if (strikethrough !== undefined) out.strikethrough = strikethrough;
    const smallCaps = boolAt(rec, "smallCaps");
    if (smallCaps !== undefined) out.smallCaps = smallCaps;
    const backgroundColor = parseColorHex(rec["backgroundColor"]);
    if (backgroundColor !== undefined) out.backgroundColor = backgroundColor;
    const foregroundColor = parseColorHex(rec["foregroundColor"]);
    if (foregroundColor !== undefined) out.foregroundColor = foregroundColor;
    const fontSizePt = parseDimensionPt(rec["fontSize"]);
    if (fontSizePt !== undefined) out.fontSizePt = fontSizePt;
    const weightedFontFamily = parseWeightedFontFamily(rec["weightedFontFamily"]);
    if (weightedFontFamily !== undefined) out.weightedFontFamily = weightedFontFamily;
    const baselineOffset = strAt(rec, "baselineOffset");
    if (baselineOffset !== undefined) out.baselineOffset = baselineOffset;
    const link = parseLink(rec["link"]);
    if (link !== undefined) out.link = link;
    return out;
}

function parseParagraphStyle(raw: unknown): ParagraphStyle {
    const rec = asRecord(raw);
    if (rec === null) return {};
    const out: ParagraphStyle = {};
    const headingId = strAt(rec, "headingId");
    if (headingId !== undefined) out.headingId = headingId;
    const namedStyleType = strAt(rec, "namedStyleType");
    if (namedStyleType !== undefined) out.namedStyleType = namedStyleType;
    const alignment = strAt(rec, "alignment");
    if (alignment !== undefined) out.alignment = alignment;
    const lineSpacing = numAt(rec, "lineSpacing");
    if (lineSpacing !== undefined) out.lineSpacing = lineSpacing;
    const direction = strAt(rec, "direction");
    if (direction !== undefined) out.direction = direction;
    const spacingMode = strAt(rec, "spacingMode");
    if (spacingMode !== undefined) out.spacingMode = spacingMode;
    const spaceAbovePt = parseDimensionPt(rec["spaceAbove"]);
    if (spaceAbovePt !== undefined) out.spaceAbovePt = spaceAbovePt;
    const spaceBelowPt = parseDimensionPt(rec["spaceBelow"]);
    if (spaceBelowPt !== undefined) out.spaceBelowPt = spaceBelowPt;
    const borderBetween = parseParagraphBorder(rec["borderBetween"]);
    if (borderBetween !== undefined) out.borderBetween = borderBetween;
    const borderTop = parseParagraphBorder(rec["borderTop"]);
    if (borderTop !== undefined) out.borderTop = borderTop;
    const borderBottom = parseParagraphBorder(rec["borderBottom"]);
    if (borderBottom !== undefined) out.borderBottom = borderBottom;
    const borderLeft = parseParagraphBorder(rec["borderLeft"]);
    if (borderLeft !== undefined) out.borderLeft = borderLeft;
    const borderRight = parseParagraphBorder(rec["borderRight"]);
    if (borderRight !== undefined) out.borderRight = borderRight;
    const indentFirstLinePt = parseDimensionPt(rec["indentFirstLine"]);
    if (indentFirstLinePt !== undefined) out.indentFirstLinePt = indentFirstLinePt;
    const indentStartPt = parseDimensionPt(rec["indentStart"]);
    if (indentStartPt !== undefined) out.indentStartPt = indentStartPt;
    const indentEndPt = parseDimensionPt(rec["indentEnd"]);
    if (indentEndPt !== undefined) out.indentEndPt = indentEndPt;
    const tabStops = parseTabStops(rec["tabStops"]);
    if (tabStops !== undefined) out.tabStops = tabStops;
    const keepLinesTogether = boolAt(rec, "keepLinesTogether");
    if (keepLinesTogether !== undefined) out.keepLinesTogether = keepLinesTogether;
    const keepWithNext = boolAt(rec, "keepWithNext");
    if (keepWithNext !== undefined) out.keepWithNext = keepWithNext;
    const avoidWidowAndOrphan = boolAt(rec, "avoidWidowAndOrphan");
    if (avoidWidowAndOrphan !== undefined) out.avoidWidowAndOrphan = avoidWidowAndOrphan;
    const shading = recordAt(rec, "shading");
    if (shading !== null) {
        const shadingColor = parseColorHex(shading["backgroundColor"]);
        if (shadingColor !== undefined) out.shadingColor = shadingColor;
    }
    const pageBreakBefore = boolAt(rec, "pageBreakBefore");
    if (pageBreakBefore !== undefined) out.pageBreakBefore = pageBreakBefore;
    return out;
}

function parseSectionStyle(raw: unknown): SectionStyle {
    const rec = asRecord(raw);
    const columnProperties: SectionColumnProperties[] = [];
    if (rec === null) return { columnProperties: columnProperties };
    for (const item of arrayAt(rec, "columnProperties")) {
        const col = asRecord(item);
        if (col === null) continue;
        columnProperties.push({
            widthPt: parseDimensionPt(col["width"]),
            paddingEndPt: parseDimensionPt(col["paddingEnd"]),
        });
    }
    return {
        columnProperties: columnProperties,
        columnSeparatorStyle: strAt(rec, "columnSeparatorStyle"),
        contentDirection: strAt(rec, "contentDirection"),
        marginTopPt: parseDimensionPt(rec["marginTop"]),
        marginBottomPt: parseDimensionPt(rec["marginBottom"]),
        marginRightPt: parseDimensionPt(rec["marginRight"]),
        marginLeftPt: parseDimensionPt(rec["marginLeft"]),
        marginHeaderPt: parseDimensionPt(rec["marginHeader"]),
        marginFooterPt: parseDimensionPt(rec["marginFooter"]),
        sectionType: strAt(rec, "sectionType"),
        defaultHeaderId: strAt(rec, "defaultHeaderId"),
        defaultFooterId: strAt(rec, "defaultFooterId"),
        firstPageHeaderId: strAt(rec, "firstPageHeaderId"),
        firstPageFooterId: strAt(rec, "firstPageFooterId"),
        evenPageHeaderId: strAt(rec, "evenPageHeaderId"),
        evenPageFooterId: strAt(rec, "evenPageFooterId"),
        useFirstPageHeaderFooter: boolAt(rec, "useFirstPageHeaderFooter"),
        pageNumberStart: numAt(rec, "pageNumberStart"),
        flipPageOrientation: boolAt(rec, "flipPageOrientation"),
    };
}

function parseDocumentStyle(raw: unknown): DocumentStyle {
    const rec = asRecord(raw);
    if (rec === null) return {};
    const background = recordAt(rec, "background");
    return {
        backgroundColor: background !== null ? parseColorHex(background["color"]) : undefined,
        defaultHeaderId: strAt(rec, "defaultHeaderId"),
        defaultFooterId: strAt(rec, "defaultFooterId"),
        evenPageHeaderId: strAt(rec, "evenPageHeaderId"),
        evenPageFooterId: strAt(rec, "evenPageFooterId"),
        firstPageHeaderId: strAt(rec, "firstPageHeaderId"),
        firstPageFooterId: strAt(rec, "firstPageFooterId"),
        useFirstPageHeaderFooter: boolAt(rec, "useFirstPageHeaderFooter"),
        useEvenPageHeaderFooter: boolAt(rec, "useEvenPageHeaderFooter"),
        pageNumberStart: numAt(rec, "pageNumberStart"),
        marginTopPt: parseDimensionPt(rec["marginTop"]),
        marginBottomPt: parseDimensionPt(rec["marginBottom"]),
        marginRightPt: parseDimensionPt(rec["marginRight"]),
        marginLeftPt: parseDimensionPt(rec["marginLeft"]),
        pageSize: parseSizePt(rec["pageSize"]),
        marginHeaderPt: parseDimensionPt(rec["marginHeader"]),
        marginFooterPt: parseDimensionPt(rec["marginFooter"]),
        useCustomHeaderFooterMargins: boolAt(rec, "useCustomHeaderFooterMargins"),
        flipPageOrientation: boolAt(rec, "flipPageOrientation"),
    };
}

function parseTableStyle(raw: unknown): TableStyle {
    const rec = asRecord(raw);
    const cols: TableColumnProperties[] = [];
    if (rec !== null) {
        for (const item of arrayAt(rec, "tableColumnProperties")) {
            const col = asRecord(item);
            if (col === null) continue;
            cols.push({
                widthType: strAt(col, "widthType"),
                widthPt: parseDimensionPt(col["width"]),
            });
        }
    }
    return { tableColumnProperties: cols };
}

function parseTableRowStyle(raw: unknown): TableRowStyle {
    const rec = asRecord(raw);
    if (rec === null) return {};
    return {
        minRowHeightPt: parseDimensionPt(rec["minRowHeight"]),
        tableHeader: boolAt(rec, "tableHeader"),
        preventOverflow: boolAt(rec, "preventOverflow"),
    };
}

function parseTableCellStyle(raw: unknown): TableCellStyle {
    const rec = asRecord(raw);
    if (rec === null) return {};
    return {
        rowSpan: numAt(rec, "rowSpan"),
        columnSpan: numAt(rec, "columnSpan"),
        backgroundColor: parseColorHex(rec["backgroundColor"]),
        borderLeft: parseTableCellBorder(rec["borderLeft"]),
        borderRight: parseTableCellBorder(rec["borderRight"]),
        borderTop: parseTableCellBorder(rec["borderTop"]),
        borderBottom: parseTableCellBorder(rec["borderBottom"]),
        paddingLeftPt: parseDimensionPt(rec["paddingLeft"]),
        paddingRightPt: parseDimensionPt(rec["paddingRight"]),
        paddingTopPt: parseDimensionPt(rec["paddingTop"]),
        paddingBottomPt: parseDimensionPt(rec["paddingBottom"]),
        contentAlignment: strAt(rec, "contentAlignment"),
    };
}

// ---------------------------------------------------------------------------
// Paragraph elements, Paragraphs, Tables, Structural elements
// ---------------------------------------------------------------------------

function parseBullet(raw: unknown): Bullet | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    return {
        listId: strOr(rec, "listId", ""),
        nestingLevel: numOr(rec, "nestingLevel", 0),
    };
}

function makeParagraphElement(
    startIndex: number,
    endIndex: number,
    content: ParagraphElementContent,
    inner: Record<string, unknown>,
): ParagraphElement {
    return {
        startIndex: startIndex,
        endIndex: endIndex,
        content: content,
        textStyle: parseTextStyle(inner["textStyle"]),
        suggestedInsertionIds: stringsAt(inner, "suggestedInsertionIds"),
        suggestedDeletionIds: stringsAt(inner, "suggestedDeletionIds"),
    };
}

function parseParagraphElement(raw: unknown): ParagraphElement | null {
    const rec = asRecord(raw);
    if (rec === null) return null;
    const startIndex = numOr(rec, "startIndex", 0);
    const endIndex = numOr(rec, "endIndex", 0);

    const textRun = recordAt(rec, "textRun");
    if (textRun !== null) {
        return makeParagraphElement(startIndex, endIndex, { kind: "textRun", text: strOr(textRun, "content", "") }, textRun);
    }
    const autoText = recordAt(rec, "autoText");
    if (autoText !== null) {
        return makeParagraphElement(startIndex, endIndex, { kind: "autoText", type: strOr(autoText, "type", "TYPE_UNSPECIFIED") }, autoText);
    }
    const pageBreak = recordAt(rec, "pageBreak");
    if (pageBreak !== null) {
        return makeParagraphElement(startIndex, endIndex, { kind: "pageBreak" }, pageBreak);
    }
    const columnBreak = recordAt(rec, "columnBreak");
    if (columnBreak !== null) {
        return makeParagraphElement(startIndex, endIndex, { kind: "columnBreak" }, columnBreak);
    }
    const footnoteReference = recordAt(rec, "footnoteReference");
    if (footnoteReference !== null) {
        return makeParagraphElement(
            startIndex,
            endIndex,
            {
                kind: "footnoteReference",
                footnoteId: strOr(footnoteReference, "footnoteId", ""),
                footnoteNumber: strOr(footnoteReference, "footnoteNumber", ""),
            },
            footnoteReference,
        );
    }
    const horizontalRule = recordAt(rec, "horizontalRule");
    if (horizontalRule !== null) {
        return makeParagraphElement(startIndex, endIndex, { kind: "horizontalRule" }, horizontalRule);
    }
    const equation = recordAt(rec, "equation");
    if (equation !== null) {
        return makeParagraphElement(startIndex, endIndex, { kind: "equation" }, equation);
    }
    const inlineObjectElement = recordAt(rec, "inlineObjectElement");
    if (inlineObjectElement !== null) {
        return makeParagraphElement(
            startIndex,
            endIndex,
            { kind: "inlineObject", inlineObjectId: strOr(inlineObjectElement, "inlineObjectId", "") },
            inlineObjectElement,
        );
    }
    const person = recordAt(rec, "person");
    if (person !== null) {
        const props = recordAt(person, "personProperties");
        return makeParagraphElement(
            startIndex,
            endIndex,
            {
                kind: "person",
                personId: strOr(person, "personId", ""),
                email: props !== null ? strOr(props, "email", "") : "",
                name: props !== null ? strOr(props, "name", "") : "",
            },
            person,
        );
    }
    const richLink = recordAt(rec, "richLink");
    if (richLink !== null) {
        const props = recordAt(richLink, "richLinkProperties");
        return makeParagraphElement(
            startIndex,
            endIndex,
            {
                kind: "richLink",
                richLinkId: strOr(richLink, "richLinkId", ""),
                title: props !== null ? strOr(props, "title", "") : "",
                uri: props !== null ? strOr(props, "uri", "") : "",
                mimeType: props !== null ? strOr(props, "mimeType", "") : "",
            },
            richLink,
        );
    }
    const dateElement = recordAt(rec, "dateElement");
    if (dateElement !== null) {
        const props = recordAt(dateElement, "dateElementProperties");
        return makeParagraphElement(
            startIndex,
            endIndex,
            {
                kind: "date",
                dateId: strOr(dateElement, "dateId", ""),
                displayText: props !== null ? strOr(props, "displayText", "") : "",
                timestamp: props !== null ? strOr(props, "timestamp", "") : "",
                dateFormat: props !== null ? strAt(props, "dateFormat") : undefined,
                timeFormat: props !== null ? strAt(props, "timeFormat") : undefined,
                timeZoneId: props !== null ? strOr(props, "timeZoneId", "") : "",
                locale: props !== null ? strOr(props, "locale", "") : "",
            },
            dateElement,
        );
    }
    return null;
}

function parseParagraph(rec: Record<string, unknown>): Paragraph {
    const elements: ParagraphElement[] = [];
    for (const item of arrayAt(rec, "elements")) {
        const parsed = parseParagraphElement(item);
        if (parsed !== null) elements.push(parsed);
    }
    return {
        elements: elements,
        paragraphStyle: parseParagraphStyle(rec["paragraphStyle"]),
        bullet: parseBullet(rec["bullet"]),
        positionedObjectIds: stringsAt(rec, "positionedObjectIds"),
    };
}

function parseCellParagraphs(items: unknown[]): ParagraphBlockElement[] {
    const out: ParagraphBlockElement[] = [];
    for (const item of items) {
        const rec = asRecord(item);
        if (rec === null) continue;
        const paragraph = recordAt(rec, "paragraph");
        if (paragraph !== null) {
            out.push({
                kind: "paragraph",
                startIndex: numOr(rec, "startIndex", 0),
                endIndex: numOr(rec, "endIndex", 0),
                paragraph: parseParagraph(paragraph),
            });
        }
    }
    return out;
}

function parseTable(rec: Record<string, unknown>): Table {
    const tableRows: TableRow[] = [];
    for (const rawRow of arrayAt(rec, "tableRows")) {
        const rowRec = asRecord(rawRow);
        if (rowRec === null) continue;
        const tableCells: TableCell[] = [];
        for (const rawCell of arrayAt(rowRec, "tableCells")) {
            const cellRec = asRecord(rawCell);
            if (cellRec === null) continue;
            tableCells.push({
                startIndex: numOr(cellRec, "startIndex", 0),
                endIndex: numOr(cellRec, "endIndex", 0),
                content: parseCellParagraphs(arrayAt(cellRec, "content")),
                tableCellStyle: parseTableCellStyle(cellRec["tableCellStyle"]),
            });
        }
        tableRows.push({
            startIndex: numOr(rowRec, "startIndex", 0),
            endIndex: numOr(rowRec, "endIndex", 0),
            tableCells: tableCells,
            tableRowStyle: parseTableRowStyle(rowRec["tableRowStyle"]),
        });
    }
    return {
        rows: numOr(rec, "rows", tableRows.length),
        columns: numOr(rec, "columns", tableRows.length > 0 ? tableRows[0].tableCells.length : 0),
        tableRows: tableRows,
        tableStyle: parseTableStyle(rec["tableStyle"]),
    };
}

function parseTableOfContents(rec: Record<string, unknown>): TableOfContents {
    const entries: TableOfContentsEntry[] = [];
    for (const item of arrayAt(rec, "content")) {
        const elRec = asRecord(item);
        if (elRec === null) continue;
        const paraRec = recordAt(elRec, "paragraph");
        if (paraRec === null) continue;
        const parsed = parseParagraph(paraRec);
        let text = "";
        let link: Link | undefined;
        for (const pe of parsed.elements) {
            if (pe.content.kind === "textRun") text += pe.content.text;
            if (link === undefined && pe.textStyle.link !== undefined) link = pe.textStyle.link;
        }
        entries.push({
            startIndex: numOr(elRec, "startIndex", 0),
            endIndex: numOr(elRec, "endIndex", 0),
            text: text.trim(),
            link: link,
        });
    }
    return { entries: entries };
}

function parseStructuralElements(items: unknown[]): StructuralElement[] {
    const out: StructuralElement[] = [];
    for (const item of items) {
        const rec = asRecord(item);
        if (rec === null) continue;
        const startIndex = numOr(rec, "startIndex", 0);
        const endIndex = numOr(rec, "endIndex", 0);

        const sectionBreak = recordAt(rec, "sectionBreak");
        if (sectionBreak !== null) {
            const sb: SectionBreak = { sectionStyle: parseSectionStyle(sectionBreak["sectionStyle"]) };
            out.push({ kind: "sectionBreak", startIndex: startIndex, endIndex: endIndex, sectionBreak: sb });
            continue;
        }
        const paragraph = recordAt(rec, "paragraph");
        if (paragraph !== null) {
            out.push({ kind: "paragraph", startIndex: startIndex, endIndex: endIndex, paragraph: parseParagraph(paragraph) });
            continue;
        }
        const table = recordAt(rec, "table");
        if (table !== null) {
            out.push({ kind: "table", startIndex: startIndex, endIndex: endIndex, table: parseTable(table) });
            continue;
        }
        const toc = recordAt(rec, "tableOfContents");
        if (toc !== null) {
            out.push({ kind: "tableOfContents", startIndex: startIndex, endIndex: endIndex, tableOfContents: parseTableOfContents(toc) });
            continue;
        }
    }
    return out;
}

// ---------------------------------------------------------------------------
// DocumentTab resources (segments, lists, namedRanges, objects)
// ---------------------------------------------------------------------------

function parseBody(raw: unknown): Body {
    const rec = asRecord(raw);
    return { content: rec !== null ? parseStructuralElements(arrayAt(rec, "content")) : [] };
}

function collectSegments(
    raw: unknown,
    kind: "header" | "footer" | "footnote",
    idField: string,
    out: Map<string, DocumentSegment>,
): void {
    const rec = asRecord(raw);
    if (rec === null) return;
    for (const key of Object.keys(rec)) {
        const entry = asRecord(rec[key]);
        if (entry === null) continue;
        const id = strOr(entry, idField, key);
        out.set(id, {
            id: id,
            kind: kind,
            content: parseStructuralElements(arrayAt(entry, "content")),
        });
    }
}

function parseNamedStyles(raw: unknown): NamedStyle[] {
    const rec = asRecord(raw);
    if (rec === null) return [];
    const out: NamedStyle[] = [];
    for (const item of arrayAt(rec, "styles")) {
        const entry = asRecord(item);
        if (entry === null) continue;
        out.push({
            namedStyleType: strOr(entry, "namedStyleType", "NAMED_STYLE_TYPE_UNSPECIFIED"),
            textStyle: parseTextStyle(entry["textStyle"]),
            paragraphStyle: parseParagraphStyle(entry["paragraphStyle"]),
        });
    }
    return out;
}

function parseLists(raw: unknown): Map<string, List> {
    const out = new Map<string, List>();
    const rec = asRecord(raw);
    if (rec === null) return out;
    for (const key of Object.keys(rec)) {
        const entry = asRecord(rec[key]);
        if (entry === null) continue;
        const props = recordAt(entry, "listProperties");
        const nestingLevels: NestingLevel[] = [];
        if (props !== null) {
            for (const rawLevel of arrayAt(props, "nestingLevels")) {
                const level = asRecord(rawLevel);
                if (level === null) continue;
                nestingLevels.push({
                    bulletAlignment: strAt(level, "bulletAlignment"),
                    glyphType: strAt(level, "glyphType"),
                    glyphFormat: strAt(level, "glyphFormat"),
                    glyphSymbol: strAt(level, "glyphSymbol"),
                    indentFirstLinePt: parseDimensionPt(level["indentFirstLine"]),
                    indentStartPt: parseDimensionPt(level["indentStart"]),
                    startNumber: numAt(level, "startNumber"),
                    textStyle: parseTextStyle(level["textStyle"]),
                });
            }
        }
        out.set(key, { nestingLevels: nestingLevels });
    }
    return out;
}

function parseDocRange(raw: unknown): DocRange | null {
    const rec = asRecord(raw);
    if (rec === null) return null;
    return {
        startIndex: numOr(rec, "startIndex", 0),
        endIndex: numOr(rec, "endIndex", 0),
        segmentId: strAt(rec, "segmentId"),
        tabId: strAt(rec, "tabId"),
    };
}

function parseNamedRanges(raw: unknown): Map<string, NamedRange[]> {
    const out = new Map<string, NamedRange[]>();
    const rec = asRecord(raw);
    if (rec === null) return out;
    for (const key of Object.keys(rec)) {
        const container = asRecord(rec[key]);
        if (container === null) continue;
        const list: NamedRange[] = [];
        for (const item of arrayAt(container, "namedRanges")) {
            const entry = asRecord(item);
            if (entry === null) continue;
            const ranges: DocRange[] = [];
            for (const rawRange of arrayAt(entry, "ranges")) {
                const parsed = parseDocRange(rawRange);
                if (parsed !== null) ranges.push(parsed);
            }
            list.push({
                namedRangeId: strOr(entry, "namedRangeId", ""),
                name: strOr(entry, "name", key),
                ranges: ranges,
            });
        }
        out.set(key, list);
    }
    return out;
}

function parseEmbeddedObject(raw: unknown): EmbeddedObject {
    const rec = asRecord(raw);
    if (rec === null) {
        return { title: "", description: "", contentUri: "", sourceUri: "" };
    }
    const imageProps = recordAt(rec, "imageProperties");
    return {
        title: strOr(rec, "title", ""),
        description: strOr(rec, "description", ""),
        size: parseSizePt(rec["size"]),
        marginTopPt: parseDimensionPt(rec["marginTop"]),
        marginBottomPt: parseDimensionPt(rec["marginBottom"]),
        marginRightPt: parseDimensionPt(rec["marginRight"]),
        marginLeftPt: parseDimensionPt(rec["marginLeft"]),
        contentUri: imageProps !== null ? strOr(imageProps, "contentUri", "") : "",
        sourceUri: imageProps !== null ? strOr(imageProps, "sourceUri", "") : "",
        angle: imageProps !== null ? numAt(imageProps, "angle") : undefined,
    };
}

function parseInlineObjects(raw: unknown): Map<string, InlineObject> {
    const out = new Map<string, InlineObject>();
    const rec = asRecord(raw);
    if (rec === null) return out;
    for (const key of Object.keys(rec)) {
        const entry = asRecord(rec[key]);
        if (entry === null) continue;
        const props = recordAt(entry, "inlineObjectProperties");
        out.set(key, {
            objectId: strOr(entry, "objectId", key),
            embeddedObject: parseEmbeddedObject(props !== null ? props["embeddedObject"] : null),
        });
    }
    return out;
}

function parsePositionedObjects(raw: unknown): Map<string, PositionedObject> {
    const out = new Map<string, PositionedObject>();
    const rec = asRecord(raw);
    if (rec === null) return out;
    for (const key of Object.keys(rec)) {
        const entry = asRecord(rec[key]);
        if (entry === null) continue;
        const props = recordAt(entry, "positionedObjectProperties");
        const positioning = props !== null ? recordAt(props, "positioning") : null;
        out.set(key, {
            objectId: strOr(entry, "objectId", key),
            layout: positioning !== null ? strAt(positioning, "layout") : undefined,
            leftOffsetPt: positioning !== null ? parseDimensionPt(positioning["leftOffset"]) : undefined,
            topOffsetPt: positioning !== null ? parseDimensionPt(positioning["topOffset"]) : undefined,
            embeddedObject: parseEmbeddedObject(props !== null ? props["embeddedObject"] : null),
        });
    }
    return out;
}

function parseDocumentTab(rec: Record<string, unknown>): DocumentTab {
    const segments = new Map<string, DocumentSegment>();
    collectSegments(rec["headers"], "header", "headerId", segments);
    collectSegments(rec["footers"], "footer", "footerId", segments);
    collectSegments(rec["footnotes"], "footnote", "footnoteId", segments);
    return {
        body: parseBody(rec["body"]),
        segments: segments,
        documentStyle: parseDocumentStyle(rec["documentStyle"]),
        namedStyles: parseNamedStyles(rec["namedStyles"]),
        lists: parseLists(rec["lists"]),
        namedRanges: parseNamedRanges(rec["namedRanges"]),
        inlineObjects: parseInlineObjects(rec["inlineObjects"]),
        positionedObjects: parsePositionedObjects(rec["positionedObjects"]),
        commentAnchors: parseCommentAnchors(rec["commentAnchors"]),
    };
}

function parseTabProperties(raw: unknown): TabProperties {
    const rec = asRecord(raw);
    if (rec === null) {
        return { tabId: "", title: "", index: 0, nestingLevel: 0 };
    }
    return {
        tabId: strOr(rec, "tabId", ""),
        title: strOr(rec, "title", ""),
        index: numOr(rec, "index", 0),
        nestingLevel: numOr(rec, "nestingLevel", 0),
        parentTabId: strAt(rec, "parentTabId"),
        iconEmoji: strAt(rec, "iconEmoji"),
    };
}

function parseTab(raw: unknown): Tab | null {
    const rec = asRecord(raw);
    if (rec === null) return null;
    const childTabs: Tab[] = [];
    for (const child of arrayAt(rec, "childTabs")) {
        const parsed = parseTab(child);
        if (parsed !== null) childTabs.push(parsed);
    }
    const docTab = recordAt(rec, "documentTab");
    return {
        tabProperties: parseTabProperties(rec["tabProperties"]),
        documentTab: docTab !== null ? parseDocumentTab(docTab) : parseDocumentTab({}),
        childTabs: childTabs,
    };
}

// ---------------------------------------------------------------------------
// BatchUpdateDocumentResponse parsing
// ---------------------------------------------------------------------------

function parseReply(raw: unknown): UpdateReply {
    const rec = asRecord(raw);
    if (rec === null) return { kind: "empty" };

    const replaceAll = recordAt(rec, "replaceAllText");
    if (replaceAll !== null) {
        return { kind: "replaceAllText", occurrencesChanged: numOr(replaceAll, "occurrencesChanged", 0) };
    }
    const createNamedRange = recordAt(rec, "createNamedRange");
    if (createNamedRange !== null) {
        return { kind: "createNamedRange", namedRangeId: strOr(createNamedRange, "namedRangeId", "") };
    }
    const insertInlineImage = recordAt(rec, "insertInlineImage");
    if (insertInlineImage !== null) {
        return { kind: "insertInlineImage", objectId: strOr(insertInlineImage, "objectId", "") };
    }
    const createHeader = recordAt(rec, "createHeader");
    if (createHeader !== null) {
        return { kind: "createHeader", headerId: strOr(createHeader, "headerId", "") };
    }
    const createFooter = recordAt(rec, "createFooter");
    if (createFooter !== null) {
        return { kind: "createFooter", footerId: strOr(createFooter, "footerId", "") };
    }
    const createFootnote = recordAt(rec, "createFootnote");
    if (createFootnote !== null) {
        return { kind: "createFootnote", footnoteId: strOr(createFootnote, "footnoteId", "") };
    }
    const addTab = recordAt(rec, "addDocumentTab");
    if (addTab !== null) {
        const tabRec = recordAt(addTab, "tab");
        const props = addTab["tabProperties"] !== undefined
            ? addTab["tabProperties"]
            : (tabRec !== null ? tabRec["tabProperties"] : null);
        return { kind: "addDocumentTab", tabProperties: parseTabProperties(props) };
    }
    const insertComment = recordAt(rec, "insertComment");
    if (insertComment !== null) {
        const thread = parseCommentThread(insertComment["commentThread"]);
        if (thread !== null) return { kind: "insertComment", commentThread: thread };
    }
    const addReply = recordAt(rec, "addCommentReply");
    if (addReply !== null) {
        const post = recordAt(addReply, "post");
        if (post !== null) return { kind: "addCommentReply", post: parseCommentPost(post) };
    }
    return { kind: "empty" };
}

// ---------------------------------------------------------------------------
// Native comments & suggestions parsing
// ---------------------------------------------------------------------------

function parseCommentAnchors(raw: unknown): Map<string, CommentAnchor> {
    const out = new Map<string, CommentAnchor>();
    const rec = asRecord(raw);
    if (rec === null) return out;
    for (const key of Object.keys(rec)) {
        const entry = asRecord(rec[key]);
        if (entry === null) continue;
        const ranges: DocRange[] = [];
        for (const r of arrayAt(entry, "ranges")) {
            const parsed = parseDocRange(r);
            if (parsed !== null) ranges.push(parsed);
        }
        const rawAnchorId = strAt(entry, "anchorId");
        const anchorId = rawAnchorId !== undefined && rawAnchorId.length > 0 ? rawAnchorId : key;
        out.set(key, { anchorId: anchorId, ranges: ranges });
    }
    return out;
}

function parsePostAuthor(raw: unknown): PostAuthor {
    const rec = asRecord(raw);
    if (rec === null) {
        return { displayName: "", anonymous: false, me: false };
    }
    return {
        displayName: strOr(rec, "displayName", ""),
        user: strAt(rec, "user"),
        anonymous: boolAt(rec, "anonymous") === true,
        me: boolAt(rec, "me") === true,
    };
}

function parseCommentPost(raw: unknown): CommentPost {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const rawCommentAction = strAt(rec, "commentAction");
    const commentAction: CommentAction | undefined =
        rawCommentAction === "RESOLVE" || rawCommentAction === "REOPEN" ? rawCommentAction : undefined;
    const rawSuggestionAction = strAt(rec, "suggestionAction");
    const suggestionAction: SuggestionAction | undefined =
        rawSuggestionAction === "ACCEPT" || rawSuggestionAction === "REJECT" ? rawSuggestionAction : undefined;
    return {
        postId: strOr(rec, "postId", ""),
        content: strOr(rec, "content", ""),
        contentHtml: strOr(rec, "contentHtml", ""),
        author: parsePostAuthor(rec["author"]),
        createTime: strOr(rec, "createTime", ""),
        updateTime: strOr(rec, "updateTime", ""),
        deleted: boolAt(rec, "deleted") === true,
        commentAction: commentAction,
        suggestionAction: suggestionAction,
        assigneeEmail: strAt(rec, "assigneeEmail"),
        fromImportedDocument: boolAt(rec, "fromImportedDocument") === true,
        fromCopiedDocument: boolAt(rec, "fromCopiedDocument") === true,
        fromDocumentComparison: boolAt(rec, "fromDocumentComparison") === true,
    };
}

function parseCommentThread(raw: unknown): CommentThread | null {
    const rec = asRecord(raw);
    if (rec === null) return null;
    const rawStatus = strAt(rec, "status");
    const status: CommentThreadStatus = rawStatus === "RESOLVED" ? "RESOLVED" : "OPEN";
    const replies: CommentPost[] = [];
    for (const item of arrayAt(rec, "replies")) {
        const replyRec = asRecord(item);
        if (replyRec !== null) replies.push(parseCommentPost(replyRec));
    }
    return {
        commentId: strOr(rec, "commentId", ""),
        anchorId: strOr(rec, "anchorId", ""),
        plainTextQuote: strOr(rec, "plainTextQuote", ""),
        status: status,
        headPost: parseCommentPost(rec["headPost"]),
        replies: replies,
    };
}

function parseSuggestionThread(raw: unknown): SuggestionThread | null {
    const rec = asRecord(raw);
    if (rec === null) return null;
    const rawStatus = strAt(rec, "status");
    const status: SuggestionThreadStatus =
        rawStatus === "ACCEPTED" || rawStatus === "REJECTED" ? rawStatus : "OPEN";
    const replies: CommentPost[] = [];
    for (const item of arrayAt(rec, "replies")) {
        const replyRec = asRecord(item);
        if (replyRec !== null) replies.push(parseCommentPost(replyRec));
    }
    return {
        suggestionId: strOr(rec, "suggestionId", ""),
        status: status,
        summaryText: strOr(rec, "summaryText", ""),
        summaryHtml: strOr(rec, "summaryHtml", ""),
        headPost: parseCommentPost(rec["headPost"]),
        replies: replies,
    };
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

function parseSuggestionResponse(raw: unknown): SuggestionResponse {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    return {
        createdSuggestionIds: stringsAt(rec, "createdSuggestionIds"),
        deletedSuggestionIds: stringsAt(rec, "deletedSuggestionIds"),
        acceptedSuggestionIds: stringsAt(rec, "acceptedSuggestionIds"),
        rejectedSuggestionIds: stringsAt(rec, "rejectedSuggestionIds"),
        updatedSummarySuggestionIds: stringsAt(rec, "updatedSummarySuggestionIds"),
    };
}
