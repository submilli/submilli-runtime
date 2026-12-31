import {
    ExtractedPresentationText,
    ExtractedSlideText,
    FindTextOptions,
    Page,
    PageElement,
    Presentation,
    SlideTextMatch,
    SpeakerNotes,
    Table,
    TableCellLocationInput,
    TextContent,
} from "./types";

// ---------------------------------------------------------------------------
// Public entry points (helpers below callers)
// ---------------------------------------------------------------------------

/**
 * Look up a slide by zero-based index or exact `objectId`.
 * @param presentation Presentation returned by `getPresentation` or `createPresentation`.
 * @param slideIndexOrId Zero-based slide index or exact slide `objectId`.
 * @returns The matching slide `Page`, or `null` when not found.
 */
export function getSlide(presentation: Readonly<Presentation>, slideIndexOrId: number | string): Page | null {
    if (typeof slideIndexOrId === "number") {
        if (!Number.isSafeInteger(slideIndexOrId) || slideIndexOrId < 0 || slideIndexOrId >= presentation.slides.length) {
            return null;
        }
        return presentation.slides[slideIndexOrId];
    }
    for (const slide of presentation.slides) {
        if (slide.objectId === slideIndexOrId) return slide;
    }
    return null;
}

/**
 * Extract the speaker notes shape ID and plain text from a slide `Page`.
 * @param slide Slide `Page` from `presentation.slides` or `getPage`.
 * @returns The `speakerNotesObjectId` (when present) and plain speaker notes text.
 */
export function getSpeakerNotes(slide: Readonly<Page>): SpeakerNotes {
    const notesPage = slide.slideProperties?.notesPage;
    if (notesPage === undefined) {
        return { text: "" };
    }
    const notesId = notesPage.notesProperties?.speakerNotesObjectId;
    if (notesId !== undefined && notesId.length > 0) {
        const found = findElementById(notesPage.pageElements, notesId);
        if (found !== null && found.content.kind === "shape") {
            return {
                speakerNotesObjectId: notesId,
                text: found.content.shape.plainText,
            };
        }
        return {
            speakerNotesObjectId: notesId,
            text: "",
        };
    }
    // Fallback: look for a BODY placeholder shape on the notes page.
    for (const el of notesPage.pageElements) {
        if (el.content.kind === "shape" && el.content.shape.placeholder?.type === "BODY") {
            return {
                speakerNotesObjectId: el.objectId.length > 0 ? el.objectId : undefined,
                text: el.content.shape.plainText,
            };
        }
    }
    return { text: "" };
}

/**
 * Extract structured per-slide text, tables, and speaker notes from an in-memory `Presentation`.
 * @param presentation Presentation returned by `getPresentation` or `createPresentation`.
 * @returns Normalized per-slide text blocks, tables, speaker notes, and combined plain text.
 */
export function extractPresentationText(presentation: Readonly<Presentation>): ExtractedPresentationText {
    const slides: ExtractedSlideText[] = [];
    const sections: string[] = [];

    for (let i = 0; i < presentation.slides.length; i += 1) {
        const slide = presentation.slides[i];
        const extracted = extractSlide(slide, i);
        slides.push(extracted);

        const heading = extracted.title.length > 0
            ? "Slide " + extracted.slideNumber.toString() + ": " + extracted.title
            : "Slide " + extracted.slideNumber.toString();
        const parts: string[] = [heading];
        if (extracted.allText.length > 0) {
            parts.push(extracted.allText);
        }
        if (extracted.speakerNotes.length > 0) {
            parts.push("Speaker notes:\n" + extracted.speakerNotes);
        }
        sections.push(parts.join("\n\n"));
    }

    return {
        presentationId: presentation.presentationId,
        title: presentation.title,
        revisionId: presentation.revisionId,
        slides: slides,
        plainText: sections.join("\n\n---\n\n"),
    };
}

/**
 * Render an in-memory `Presentation` as readable Markdown with slide headings,
 * body text, tables, and speaker notes.
 * @param presentation Presentation returned by `getPresentation` or `createPresentation`.
 * @returns Markdown string.
 */
export function toMarkdown(presentation: Readonly<Presentation>): string {
    const extracted = extractPresentationText(presentation);
    const out: string[] = [];
    if (presentation.title.length > 0) {
        out.push("# " + presentation.title);
    }
    for (const slide of extracted.slides) {
        const suffix = slide.isSkipped ? " (skipped)" : "";
        const heading = slide.title.length > 0
            ? "## Slide " + slide.slideNumber.toString() + ": " + slide.title + suffix
            : "## Slide " + slide.slideNumber.toString() + suffix;
        const blocks: string[] = [heading];
        let skippedTitle = false;
        for (const text of slide.texts) {
            if (!skippedTitle && slide.title.length > 0 && text === slide.title) {
                skippedTitle = true;
                continue;
            }
            blocks.push(text);
        }
        for (const table of slide.tables) {
            const md = tableRowsToMarkdown(table);
            if (md.length > 0) blocks.push(md);
        }
        if (slide.speakerNotes.length > 0) {
            const quoted = slide.speakerNotes
                .split("\n")
                .map((line) => (line.length > 0 ? "> " + line : ">"))
                .join("\n");
            blocks.push("> **Speaker notes:**\n" + quoted);
        }
        out.push(blocks.join("\n\n"));
    }
    return out.join("\n\n---\n\n");
}

/**
 * Find exact UTF-16 text occurrences across shapes in a presentation (and optionally speaker notes),
 * returning object IDs and `[startIndex, endIndex)` spans suitable for `batchUpdate`.
 * @param presentation Presentation to search.
 * @param query Non-empty substring to locate.
 * @param options Optional `matchCase` (default `true`), `includeSpeakerNotes` (default `false`), and `slideObjectId`.
 * @returns Matching `SlideTextMatch` entries.
 */
export function findText(
    presentation: Readonly<Presentation>,
    query: string,
    options: Readonly<FindTextOptions> = {},
): SlideTextMatch[] {
    if (query.length === 0) return [];
    const matchCase = options.matchCase !== false;
    const includeNotes = options.includeSpeakerNotes === true;
    const filterSlideId = options.slideObjectId;
    const out: SlideTextMatch[] = [];

    for (let i = 0; i < presentation.slides.length; i += 1) {
        const slide = presentation.slides[i];
        if (filterSlideId !== undefined && filterSlideId.length > 0 && slide.objectId !== filterSlideId) {
            continue;
        }
        searchElements(slide.pageElements, i, slide.objectId, false, query, matchCase, out);
        if (includeNotes) {
            const notesPage = slide.slideProperties?.notesPage;
            if (notesPage !== undefined) {
                searchElements(notesPage.pageElements, i, slide.objectId, true, query, matchCase, out);
            }
        }
    }
    return out;
}

// ---------------------------------------------------------------------------
// Internal extraction and search helpers
// ---------------------------------------------------------------------------

function extractSlide(slide: Page, index: number): ExtractedSlideText {
    const texts: string[] = [];
    const tables: string[][][] = [];
    const titleHolder: { value: string } = { value: "" };
    collectSlideElements(slide.pageElements, texts, tables, titleHolder);

    const title = titleHolder.value.length > 0
        ? titleHolder.value
        : (texts.length > 0 ? firstLine(texts[0]) : "");
    const notes = getSpeakerNotes(slide);

    const allParts: string[] = [];
    for (const t of texts) {
        allParts.push(t);
    }
    for (const table of tables) {
        const lines: string[] = [];
        for (const row of table) {
            lines.push(row.join("\t"));
        }
        if (lines.length > 0) allParts.push(lines.join("\n"));
    }

    return {
        slideIndex: index,
        slideNumber: index + 1,
        slideObjectId: slide.objectId,
        isSkipped: slide.slideProperties?.isSkipped === true,
        title: title,
        texts: texts,
        tables: tables,
        speakerNotesObjectId: notes.speakerNotesObjectId,
        speakerNotes: notes.text,
        allText: allParts.join("\n\n"),
    };
}

function collectSlideElements(
    elements: PageElement[],
    texts: string[],
    tables: string[][][],
    titleHolder: { value: string },
): void {
    for (const el of elements) {
        const c = el.content;
        if (c.kind === "shape") {
            const text = c.shape.plainText.trim();
            if (text.length > 0) {
                texts.push(text);
                const phType = c.shape.placeholder?.type;
                if (titleHolder.value.length === 0 && (phType === "TITLE" || phType === "CENTERED_TITLE")) {
                    titleHolder.value = firstLine(text);
                }
            }
        } else if (c.kind === "wordArt") {
            const text = c.renderedText.trim();
            if (text.length > 0) {
                texts.push(text);
            }
        } else if (c.kind === "table") {
            tables.push(extractTableRows(c.table));
        } else if (c.kind === "elementGroup") {
            collectSlideElements(c.children, texts, tables, titleHolder);
        }
    }
}

function extractTableRows(table: Table): string[][] {
    const rows: string[][] = [];
    for (const row of table.tableRows) {
        const cells: string[] = [];
        for (const cell of row.tableCells) {
            cells.push(cell.plainText.trim());
        }
        rows.push(cells);
    }
    return rows;
}

function tableRowsToMarkdown(rows: string[][]): string {
    let cols = 0;
    for (const row of rows) {
        if (row.length > cols) cols = row.length;
    }
    if (rows.length === 0 || cols === 0) return "";
    const sanitize = (cell: string): string =>
        cell.replaceAll("\r\n", " ").replaceAll("\r", " ").replaceAll("\n", " ").replaceAll("\u000b", " ").replaceAll("|", "\\|");
    const padRow = (row: string[]): string[] => {
        const padded: string[] = [];
        for (let c = 0; c < cols; c += 1) {
            padded.push(c < row.length ? sanitize(row[c]) : "");
        }
        return padded;
    };
    const lines: string[] = [];
    lines.push("| " + padRow(rows[0]).join(" | ") + " |");
    const sep: string[] = [];
    for (let c = 0; c < cols; c += 1) sep.push("---");
    lines.push("| " + sep.join(" | ") + " |");
    for (let r = 1; r < rows.length; r += 1) {
        lines.push("| " + padRow(rows[r]).join(" | ") + " |");
    }
    return lines.join("\n");
}

function findElementById(elements: PageElement[], objectId: string): PageElement | null {
    for (const el of elements) {
        if (el.objectId === objectId) return el;
        if (el.content.kind === "elementGroup") {
            const nested = findElementById(el.content.children, objectId);
            if (nested !== null) return nested;
        }
    }
    return null;
}

function searchElements(
    elements: PageElement[],
    slideIndex: number,
    slideObjectId: string,
    inSpeakerNotes: boolean,
    query: string,
    matchCase: boolean,
    out: SlideTextMatch[],
): void {
    for (const el of elements) {
        const c = el.content;
        if (c.kind === "shape" && c.shape.text !== undefined) {
            searchTextContent(c.shape.text, slideIndex, slideObjectId, el.objectId, inSpeakerNotes, undefined, query, matchCase, out);
        } else if (c.kind === "table") {
            for (const row of c.table.tableRows) {
                for (const cell of row.tableCells) {
                    if (cell.text !== undefined) {
                        searchTextContent(
                            cell.text,
                            slideIndex,
                            slideObjectId,
                            el.objectId,
                            inSpeakerNotes,
                            { rowIndex: cell.rowIndex, columnIndex: cell.columnIndex },
                            query,
                            matchCase,
                            out,
                        );
                    }
                }
            }
        } else if (c.kind === "elementGroup") {
            searchElements(c.children, slideIndex, slideObjectId, inSpeakerNotes, query, matchCase, out);
        }
    }
}

function searchTextContent(
    content: TextContent,
    slideIndex: number,
    slideObjectId: string,
    objectId: string,
    inSpeakerNotes: boolean,
    cellLocation: TableCellLocationInput | undefined,
    needle: string,
    matchCase: boolean,
    out: SlideTextMatch[],
): void {
    let combined = "";
    const charIndices: number[] = [];
    for (const el of content.textElements) {
        const c = el.content;
        if (c.kind !== "textRun") continue;
        if (c.text.length === 0) continue;
        combined += c.text;
        for (let i = 0; i < c.text.length; i += 1) {
            charIndices.push(el.startIndex + i);
        }
    }
    if (combined.length === 0) return;

    const search = buildSearchHaystack(combined, needle, matchCase);
    const haystack = search.haystack;
    const target = search.target;
    const toSrcStart = search.toSrcStart;
    const toSrcEnd = search.toSrcEnd;
    if (target.length === 0 || target.length > haystack.length) return;

    let offset = 0;
    while (offset <= haystack.length - target.length) {
        const found = haystack.indexOf(target, offset);
        if (found < 0) break;
        const endPos = found + target.length;
        if (
            toSrcStart.length > 0 && (
                (found > 0 && toSrcStart[found] === toSrcStart[found - 1])
                || (endPos < toSrcStart.length && toSrcStart[endPos] === toSrcStart[endPos - 1])
            )
        ) {
            offset = found + 1;
            continue;
        }
        const srcStart = toSrcStart.length > 0 ? toSrcStart[found] : found;
        const srcEnd = toSrcEnd.length > 0 ? toSrcEnd[endPos - 1] : endPos;
        if (
            toSrcStart.length === 0 && (
                splitsSurrogatePair(combined, srcStart)
                || splitsSurrogatePair(combined, srcEnd)
            )
        ) {
            offset = found + 1;
            continue;
        }
        const srcLast = srcEnd - 1;
        let contiguous = true;
        for (let k = srcStart + 1; k < srcEnd; k += 1) {
            if (charIndices[k] !== charIndices[k - 1] + 1) {
                contiguous = false;
                break;
            }
        }
        if (contiguous) {
            const match: SlideTextMatch = {
                slideIndex: slideIndex,
                slideObjectId: slideObjectId,
                objectId: objectId,
                inSpeakerNotes: inSpeakerNotes,
                text: combined.slice(srcStart, srcEnd),
                startIndex: charIndices[srcStart],
                endIndex: charIndices[srcLast] + 1,
            };
            if (cellLocation !== undefined) {
                match.cellLocation = { rowIndex: cellLocation.rowIndex, columnIndex: cellLocation.columnIndex };
            }
            out.push(match);
            offset = endPos;
        } else {
            offset = found + 1;
        }
    }
}

// For case-insensitive search, lowercase per Unicode code point (preserving astral surrogate
// pairs), fold Greek final sigma (`ς` -> `σ`) so matching is independent of word boundaries,
// and map every lowercased UTF-16 code unit back to its source span `[toSrcStart, toSrcEnd)`.
// When `matchCase` is true, empty `toSrcStart`/`toSrcEnd` arrays signal direct source indexing.
function buildSearchHaystack(
    combined: string,
    needle: string,
    matchCase: boolean,
): { haystack: string; target: string; toSrcStart: number[]; toSrcEnd: number[] } {
    if (matchCase) {
        return { haystack: combined, target: needle, toSrcStart: [], toSrcEnd: [] };
    }
    let haystack = "";
    const toSrcStart: number[] = [];
    const toSrcEnd: number[] = [];
    let i = 0;
    while (i < combined.length) {
        const hi = combined.charCodeAt(i);
        let cpLen = 1;
        if (hi >= 0xd800 && hi <= 0xdbff && i + 1 < combined.length) {
            const lo = combined.charCodeAt(i + 1);
            if (lo >= 0xdc00 && lo <= 0xdfff) {
                cpLen = 2;
            }
        }
        const folded = combined.slice(i, i + cpLen).toLowerCase().replaceAll("\u03c2", "\u03c3");
        haystack += folded;
        for (let j = 0; j < folded.length; j += 1) {
            toSrcStart.push(i);
            toSrcEnd.push(i + cpLen);
        }
        i += cpLen;
    }
    const target = needle.toLowerCase().replaceAll("\u03c2", "\u03c3");
    return { haystack: haystack, target: target, toSrcStart: toSrcStart, toSrcEnd: toSrcEnd };
}

function splitsSurrogatePair(text: string, pos: number): boolean {
    if (pos <= 0 || pos >= text.length) return false;
    const prev = text.charCodeAt(pos - 1);
    const next = text.charCodeAt(pos);
    return prev >= 0xd800 && prev <= 0xdbff && next >= 0xdc00 && next <= 0xdfff;
}

function firstLine(text: string): string {
    const normalized = text.replaceAll("\r\n", "\n").replaceAll("\r", "\n").replaceAll("\u000b", "\n");
    const idx = normalized.indexOf("\n");
    return (idx >= 0 ? normalized.slice(0, idx) : normalized).trim();
}
