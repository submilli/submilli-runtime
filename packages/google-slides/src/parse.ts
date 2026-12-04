import {
    AffineTransform,
    BaselineOffset,
    BatchUpdateResult,
    ColorHex,
    Image,
    LayoutProperties,
    Line,
    Link,
    MasterProperties,
    NotesProperties,
    Page,
    PageElement,
    PageElementContent,
    PageType,
    Placeholder,
    Presentation,
    Shape,
    SheetsChart,
    SizePt,
    SlideProperties,
    SpeakerSpotlight,
    Table,
    TableCell,
    TableRow,
    TextContent,
    TextElement,
    TextStyle,
    Thumbnail,
    UpdateReply,
    Video,
} from "./types";

const EMU_PER_PT = 12700;

// ---------------------------------------------------------------------------
// Public entry points (helpers below callers)
// ---------------------------------------------------------------------------

export function parsePresentation(raw: unknown): Presentation {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const slides: Page[] = [];
    for (const item of arrayAt(rec, "slides")) {
        slides.push(parsePage(item, "SLIDE"));
    }
    const masters: Page[] = [];
    for (const item of arrayAt(rec, "masters")) {
        masters.push(parsePage(item, "MASTER"));
    }
    const layouts: Page[] = [];
    for (const item of arrayAt(rec, "layouts")) {
        layouts.push(parsePage(item, "LAYOUT"));
    }
    const rawNotesMaster = asRecord(rec["notesMaster"]);
    return {
        presentationId: strAt(rec, "presentationId"),
        title: strAt(rec, "title"),
        revisionId: strAt(rec, "revisionId"),
        locale: optStrAt(rec, "locale"),
        pageSize: parseSizePt(rec["pageSize"]),
        slides: slides,
        masters: masters,
        layouts: layouts,
        notesMaster: rawNotesMaster !== null ? parsePage(rawNotesMaster, "NOTES_MASTER") : undefined,
    };
}

export function parsePage(raw: unknown, fallbackType: PageType = "SLIDE"): Page {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const pageElements: PageElement[] = [];
    for (const el of arrayAt(rec, "pageElements")) {
        pageElements.push(parsePageElement(el));
    }
    const pageType = parsePageType(rec["pageType"], fallbackType);
    const rawSlide = asRecord(rec["slideProperties"]);
    const rawLayout = asRecord(rec["layoutProperties"]);
    const rawMaster = asRecord(rec["masterProperties"]);
    const rawNotes = asRecord(rec["notesProperties"]);
    return {
        objectId: strAt(rec, "objectId"),
        pageType: pageType,
        revisionId: optStrAt(rec, "revisionId"),
        pageElements: pageElements,
        slideProperties: rawSlide !== null ? parseSlideProperties(rawSlide) : undefined,
        layoutProperties: rawLayout !== null ? parseLayoutProperties(rawLayout) : undefined,
        masterProperties: rawMaster !== null ? parseMasterProperties(rawMaster) : undefined,
        notesProperties: rawNotes !== null ? parseNotesProperties(rawNotes) : undefined,
    };
}

export function parseThumbnail(raw: unknown): Thumbnail {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    return {
        contentUrl: strAt(rec, "contentUrl"),
        width: numAt(rec, "width") ?? 0,
        height: numAt(rec, "height") ?? 0,
    };
}

export function parseBatchUpdateResult(raw: unknown): BatchUpdateResult {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    const writeControl = asRecord(rec["writeControl"]);
    const revisionId = writeControl !== null ? strAt(writeControl, "requiredRevisionId") : "";
    const replies: UpdateReply[] = [];
    for (const item of arrayAt(rec, "replies")) {
        replies.push(parseUpdateReply(item));
    }
    return {
        presentationId: strAt(rec, "presentationId"),
        revisionId: revisionId,
        replies: replies,
    };
}

// ---------------------------------------------------------------------------
// Page & element parsers
// ---------------------------------------------------------------------------

function parsePageType(raw: unknown, fallback: PageType): PageType {
    if (
        raw === "SLIDE"
        || raw === "MASTER"
        || raw === "LAYOUT"
        || raw === "NOTES"
        || raw === "NOTES_MASTER"
    ) {
        return raw;
    }
    return fallback;
}

function parseSlideProperties(rec: Record<string, unknown>): SlideProperties {
    const rawNotesPage = asRecord(rec["notesPage"]);
    return {
        layoutObjectId: optStrAt(rec, "layoutObjectId"),
        masterObjectId: optStrAt(rec, "masterObjectId"),
        notesPage: rawNotesPage !== null ? parsePage(rawNotesPage, "NOTES") : undefined,
        isSkipped: rec["isSkipped"] === true,
    };
}

function parseLayoutProperties(rec: Record<string, unknown>): LayoutProperties {
    return {
        masterObjectId: optStrAt(rec, "masterObjectId"),
        name: optStrAt(rec, "name"),
        displayName: optStrAt(rec, "displayName"),
    };
}

function parseMasterProperties(rec: Record<string, unknown>): MasterProperties {
    return {
        displayName: optStrAt(rec, "displayName"),
    };
}

function parseNotesProperties(rec: Record<string, unknown>): NotesProperties {
    return {
        speakerNotesObjectId: optStrAt(rec, "speakerNotesObjectId"),
    };
}

function parsePageElement(raw: unknown): PageElement {
    const rec: Record<string, unknown> = asRecord(raw) ?? {};
    return {
        objectId: strAt(rec, "objectId"),
        title: optStrAt(rec, "title"),
        description: optStrAt(rec, "description"),
        size: parseSizePt(rec["size"]),
        transform: parseTransform(rec["transform"]),
        content: parsePageElementContent(rec),
    };
}

function parsePageElementContent(rec: Record<string, unknown>): PageElementContent {
    const rawShape = asRecord(rec["shape"]);
    if (rawShape !== null) {
        return { kind: "shape", shape: parseShape(rawShape) };
    }
    const rawTable = asRecord(rec["table"]);
    if (rawTable !== null) {
        return { kind: "table", table: parseTable(rawTable) };
    }
    const rawImage = asRecord(rec["image"]);
    if (rawImage !== null) {
        return { kind: "image", image: parseImage(rawImage) };
    }
    const rawVideo = asRecord(rec["video"]);
    if (rawVideo !== null) {
        return { kind: "video", video: parseVideo(rawVideo) };
    }
    const rawLine = asRecord(rec["line"]);
    if (rawLine !== null) {
        return { kind: "line", line: parseLine(rawLine) };
    }
    const rawChart = asRecord(rec["sheetsChart"]);
    if (rawChart !== null) {
        return { kind: "sheetsChart", sheetsChart: parseSheetsChart(rawChart) };
    }
    const rawGroup = asRecord(rec["elementGroup"]);
    if (rawGroup !== null) {
        const children: PageElement[] = [];
        for (const child of arrayAt(rawGroup, "children")) {
            children.push(parsePageElement(child));
        }
        return { kind: "elementGroup", children: children };
    }
    const rawWordArt = asRecord(rec["wordArt"]);
    if (rawWordArt !== null) {
        return { kind: "wordArt", renderedText: strAt(rawWordArt, "renderedText") };
    }
    const rawSpotlight = asRecord(rec["speakerSpotlight"]);
    if (rawSpotlight !== null) {
        const spotlight: SpeakerSpotlight = {};
        return { kind: "speakerSpotlight", speakerSpotlight: spotlight };
    }
    return { kind: "unknown" };
}

function parseShape(rec: Record<string, unknown>): Shape {
    const rawText = asRecord(rec["text"]);
    const text = rawText !== null ? parseTextContent(rawText) : undefined;
    const rawPlaceholder = asRecord(rec["placeholder"]);
    return {
        shapeType: strAt(rec, "shapeType"),
        text: text,
        placeholder: rawPlaceholder !== null ? parsePlaceholder(rawPlaceholder) : undefined,
        plainText: text !== undefined ? text.plainText : "",
    };
}

function parsePlaceholder(rec: Record<string, unknown>): Placeholder {
    return {
        type: strAt(rec, "type"),
        index: numAt(rec, "index"),
        parentObjectId: optStrAt(rec, "parentObjectId"),
    };
}

function parseTextContent(rec: Record<string, unknown>): TextContent {
    const textElements: TextElement[] = [];
    let rawPlain = "";
    for (const item of arrayAt(rec, "textElements")) {
        const elRec = asRecord(item);
        if (elRec === null) continue;
        const startIndex = numAt(elRec, "startIndex") ?? 0;
        const endIndex = numAt(elRec, "endIndex") ?? startIndex;
        const rawRun = asRecord(elRec["textRun"]);
        if (rawRun !== null) {
            const content = strAt(rawRun, "content");
            rawPlain += content;
            textElements.push({
                startIndex: startIndex,
                endIndex: endIndex,
                content: {
                    kind: "textRun",
                    text: content,
                    style: parseTextStyle(rawRun["style"]),
                },
            });
            continue;
        }
        const rawMarker = asRecord(elRec["paragraphMarker"]);
        if (rawMarker !== null) {
            const bullet = asRecord(rawMarker["bullet"]);
            textElements.push({
                startIndex: startIndex,
                endIndex: endIndex,
                content: {
                    kind: "paragraphMarker",
                    bulletListId: bullet !== null ? optStrAt(bullet, "listId") : undefined,
                    nestingLevel: bullet !== null ? numAt(bullet, "nestingLevel") : undefined,
                },
            });
            continue;
        }
        const rawAuto = asRecord(elRec["autoText"]);
        if (rawAuto !== null) {
            const content = strAt(rawAuto, "content");
            rawPlain += content;
            textElements.push({
                startIndex: startIndex,
                endIndex: endIndex,
                content: {
                    kind: "autoText",
                    autoTextType: strAt(rawAuto, "type"),
                    text: content,
                    style: parseTextStyle(rawAuto["style"]),
                },
            });
        }
    }
    // Google Slides terminates every non-empty text body with a single trailing `\n`.
    const plainText = rawPlain.endsWith("\n") ? rawPlain.slice(0, -1) : rawPlain;
    return {
        textElements: textElements,
        plainText: plainText,
    };
}

function parseTextStyle(raw: unknown): TextStyle {
    const rec = asRecord(raw);
    if (rec === null) return {};
    const out: TextStyle = {};
    if (typeof rec["bold"] === "boolean") out.bold = rec["bold"];
    if (typeof rec["italic"] === "boolean") out.italic = rec["italic"];
    if (typeof rec["underline"] === "boolean") out.underline = rec["underline"];
    if (typeof rec["strikethrough"] === "boolean") out.strikethrough = rec["strikethrough"];
    if (typeof rec["smallCaps"] === "boolean") out.smallCaps = rec["smallCaps"];
    const fontFamily = optStrAt(rec, "fontFamily");
    if (fontFamily !== undefined) out.fontFamily = fontFamily;
    const fontSizePt = parseDimensionPt(rec["fontSize"]);
    if (fontSizePt !== undefined) out.fontSizePt = fontSizePt;
    const fg = parseOptionalColor(rec["foregroundColor"]);
    if (fg !== undefined) out.foregroundColor = fg;
    const bg = parseOptionalColor(rec["backgroundColor"]);
    if (bg !== undefined) out.backgroundColor = bg;
    const baseline = rec["baselineOffset"];
    if (
        baseline === "BASELINE_OFFSET_UNSPECIFIED"
        || baseline === "NONE"
        || baseline === "SUPERSCRIPT"
        || baseline === "SUBSCRIPT"
    ) {
        out.baselineOffset = baseline as BaselineOffset;
    }
    const link = parseLink(rec["link"]);
    if (link !== undefined) out.link = link;
    return out;
}

function parseLink(raw: unknown): Link | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const url = optStrAt(rec, "url");
    if (url !== undefined) return { kind: "url", url: url };
    const relativeLink = optStrAt(rec, "relativeLink");
    if (relativeLink !== undefined) return { kind: "relativeSlide", relativeLink: relativeLink };
    const pageObjectId = optStrAt(rec, "pageObjectId");
    if (pageObjectId !== undefined) return { kind: "pageObjectId", pageObjectId: pageObjectId };
    const slideIndex = numAt(rec, "slideIndex");
    if (slideIndex !== undefined) return { kind: "slideIndex", slideIndex: slideIndex };
    return undefined;
}

function parseTable(rec: Record<string, unknown>): Table {
    const tableRows: TableRow[] = [];
    const rawRows = arrayAt(rec, "tableRows");
    for (let r = 0; r < rawRows.length; r += 1) {
        const rowRec: Record<string, unknown> = asRecord(rawRows[r]) ?? {};
        const tableCells: TableCell[] = [];
        const rawCells = arrayAt(rowRec, "tableCells");
        for (let c = 0; c < rawCells.length; c += 1) {
            const cellRec: Record<string, unknown> = asRecord(rawCells[c]) ?? {};
            const loc = asRecord(cellRec["location"]);
            const rawText = asRecord(cellRec["text"]);
            const text = rawText !== null ? parseTextContent(rawText) : undefined;
            tableCells.push({
                rowIndex: (loc !== null ? numAt(loc, "rowIndex") : undefined) ?? r,
                columnIndex: (loc !== null ? numAt(loc, "columnIndex") : undefined) ?? c,
                rowSpan: numAt(cellRec, "rowSpan") ?? 1,
                columnSpan: numAt(cellRec, "columnSpan") ?? 1,
                text: text,
                plainText: text !== undefined ? text.plainText : "",
            });
        }
        tableRows.push({
            rowHeightPt: parseDimensionPt(rowRec["rowHeight"]),
            tableCells: tableCells,
        });
    }
    return {
        rows: numAt(rec, "rows") ?? tableRows.length,
        columns: numAt(rec, "columns") ?? (tableRows.length > 0 ? tableRows[0].tableCells.length : 0),
        tableRows: tableRows,
    };
}

function parseImage(rec: Record<string, unknown>): Image {
    return {
        contentUrl: optStrAt(rec, "contentUrl"),
        sourceUrl: optStrAt(rec, "sourceUrl"),
    };
}

function parseVideo(rec: Record<string, unknown>): Video {
    return {
        source: optStrAt(rec, "source"),
        id: optStrAt(rec, "id"),
        url: optStrAt(rec, "url"),
    };
}

function parseLine(rec: Record<string, unknown>): Line {
    return {
        lineType: optStrAt(rec, "lineType"),
        lineCategory: optStrAt(rec, "lineCategory"),
    };
}

function parseSheetsChart(rec: Record<string, unknown>): SheetsChart {
    return {
        spreadsheetId: strAt(rec, "spreadsheetId"),
        chartId: numAt(rec, "chartId") ?? 0,
        contentUrl: optStrAt(rec, "contentUrl"),
    };
}

function parseUpdateReply(raw: unknown): UpdateReply {
    const rec = asRecord(raw);
    if (rec === null || Object.keys(rec).length === 0) {
        return { kind: "empty" };
    }
    const createSlide = asRecord(rec["createSlide"]);
    if (createSlide !== null) return { kind: "createSlide", objectId: strAt(createSlide, "objectId") };
    const createShape = asRecord(rec["createShape"]);
    if (createShape !== null) return { kind: "createShape", objectId: strAt(createShape, "objectId") };
    const createTable = asRecord(rec["createTable"]);
    if (createTable !== null) return { kind: "createTable", objectId: strAt(createTable, "objectId") };
    const createImage = asRecord(rec["createImage"]);
    if (createImage !== null) return { kind: "createImage", objectId: strAt(createImage, "objectId") };
    const duplicateObject = asRecord(rec["duplicateObject"]);
    if (duplicateObject !== null) return { kind: "duplicateObject", objectId: strAt(duplicateObject, "objectId") };
    const replaceAllText = asRecord(rec["replaceAllText"]);
    if (replaceAllText !== null) {
        return { kind: "replaceAllText", occurrencesChanged: numAt(replaceAllText, "occurrencesChanged") ?? 0 };
    }
    const replaceShapesImg = asRecord(rec["replaceAllShapesWithImage"]);
    if (replaceShapesImg !== null) {
        return {
            kind: "replaceAllShapesWithImage",
            occurrencesChanged: numAt(replaceShapesImg, "occurrencesChanged") ?? 0,
        };
    }
    return { kind: "unknown", raw: rec };
}

// ---------------------------------------------------------------------------
// Primitive dimension, color, and JSON helpers
// ---------------------------------------------------------------------------

function parseSizePt(raw: unknown): SizePt | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const widthPt = parseDimensionPt(rec["width"]);
    const heightPt = parseDimensionPt(rec["height"]);
    if (widthPt === undefined && heightPt === undefined) return undefined;
    return { widthPt: widthPt, heightPt: heightPt };
}

function parseDimensionPt(raw: unknown): number | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const unit = strAt(rec, "unit");
    const rawMag = rec["magnitude"];
    let mag: number | undefined;
    if (rawMag === undefined) {
        // Proto3 omits `magnitude` when the value is 0 (only when a valid unit is present).
        mag = unit === "PT" || unit === "EMU" ? 0 : undefined;
    } else if (typeof rawMag === "number" && Number.isFinite(rawMag)) {
        mag = rawMag;
    } else {
        return undefined;
    }
    if (mag === undefined) return undefined;
    if (unit === "PT") return mag;
    if (unit === "EMU") return mag / EMU_PER_PT;
    return mag;
}

function parseTransform(raw: unknown): AffineTransform | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const unit = strAt(rec, "unit");
    const scale = unit === "EMU" ? 1 / EMU_PER_PT : 1;
    // Proto3 omits 0.0 double fields (e.g. cos(±90°) = 0 on 90°/270°-rotated elements).
    return {
        scaleX: numAt(rec, "scaleX") ?? 0,
        scaleY: numAt(rec, "scaleY") ?? 0,
        shearX: numAt(rec, "shearX") ?? 0,
        shearY: numAt(rec, "shearY") ?? 0,
        translateXPt: (numAt(rec, "translateX") ?? 0) * scale,
        translateYPt: (numAt(rec, "translateY") ?? 0) * scale,
    };
}

function parseOptionalColor(raw: unknown): ColorHex | undefined {
    const rec = asRecord(raw);
    if (rec === null) return undefined;
    const opaque = asRecord(rec["opaqueColor"]);
    if (opaque === null) return undefined;
    const rgb = asRecord(opaque["rgbColor"]);
    if (rgb === null) return undefined;
    // Proto3 omits RGB channels that are 0.0 -> `#000000`.
    const r = clampChannel(numAt(rgb, "red") ?? 0);
    const g = clampChannel(numAt(rgb, "green") ?? 0);
    const b = clampChannel(numAt(rgb, "blue") ?? 0);
    return "#" + toHex2(r) + toHex2(g) + toHex2(b);
}

function clampChannel(v: number): number {
    const scaled = Math.round(v * 255);
    if (scaled < 0) return 0;
    if (scaled > 255) return 255;
    return scaled;
}

function toHex2(n: number): string {
    const s = n.toString(16);
    return s.length === 1 ? "0" + s : s;
}

function asRecord(v: unknown): Record<string, unknown> | null {
    if (v === null || v === undefined || typeof v !== "object" || Array.isArray(v)) return null;
    return v as Record<string, unknown>;
}

function arrayAt(rec: Record<string, unknown>, key: string): unknown[] {
    const v = rec[key];
    return Array.isArray(v) ? v : [];
}

function strAt(rec: Record<string, unknown>, key: string): string {
    const v = rec[key];
    return typeof v === "string" ? v : "";
}

function optStrAt(rec: Record<string, unknown>, key: string): string | undefined {
    const v = rec[key];
    return typeof v === "string" && v.length > 0 ? v : undefined;
}

function numAt(rec: Record<string, unknown>, key: string): number | undefined {
    const v = rec[key];
    return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}
