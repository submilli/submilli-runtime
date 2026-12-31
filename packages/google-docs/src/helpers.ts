import {
    Bullet,
    CommentThread,
    DocRange,
    Document,
    DocumentTab,
    ExtractedTable,
    ExtractedTableCell,
    FindTextOptions,
    Paragraph,
    ParagraphBlockElement,
    ParagraphElement,
    PlainTextOptions,
    StructuralElement,
    Tab,
    TabFilterOptions,
    Table,
    TextMatch,
} from "./types";

// ---------------------------------------------------------------------------
// Public entry points (helpers below callers)
// ---------------------------------------------------------------------------

/**
 * Return all tabs in pre-order (parents before their `childTabs`).
 * @param doc Document returned by `getDocument` or `createDocument`.
 * @returns Flat array of every tab in the document.
 */
export function flattenTabs(doc: Readonly<Document>): Tab[] {
    return flattenTabList(doc.tabs);
}

/**
 * Find a tab by exact `tabId`, or by exact `title` if no ID matches.
 * @param doc Document to search.
 * @param tabIdOrTitle Exact tab ID or tab title.
 * @returns The matching `Tab`, or `null` when not found.
 */
export function getTab(doc: Readonly<Document>, tabIdOrTitle: string): Tab | null {
    const all = flattenTabs(doc);
    for (const tab of all) {
        if (tab.tabProperties.tabId === tabIdOrTitle) return tab;
    }
    for (const tab of all) {
        if (tab.tabProperties.title === tabIdOrTitle) return tab;
    }
    return null;
}

/**
 * Extract readable plain text from one tab or the entire document.
 * @param doc Document to render.
 * @param options Optional tab selector and header/footer toggle.
 * @returns Plain text string.
 */
export function toPlainText(doc: Readonly<Document>, options: Readonly<PlainTextOptions> = {}): string {
    const tabs = selectTabs(doc, options.tabId);
    const sections: string[] = [];
    for (const tab of tabs) {
        let text = "";
        if (options.includeHeadersFooters === true) {
            for (const seg of tab.documentTab.segments.values()) {
                if (seg.kind !== "header") continue;
                const h = elementsPlainText(seg.content).trim();
                if (h.length > 0) text += h + "\n\n";
            }
        }
        text += elementsPlainText(tab.documentTab.body.content);
        if (options.includeHeadersFooters === true) {
            for (const seg of tab.documentTab.segments.values()) {
                if (seg.kind !== "footer") continue;
                const f = elementsPlainText(seg.content).trim();
                if (f.length > 0) text += "\n" + f + "\n";
            }
        }
        if (tabs.length > 1 && tab.tabProperties.title.length > 0) {
            sections.push("# " + tab.tabProperties.title + "\n\n" + text.trimEnd());
        } else {
            sections.push(text.trimEnd());
        }
    }
    return sections.join("\n\n");
}

/**
 * Render one tab or the entire document as clean Markdown (headings, emphasis,
 * inline code, links, lists, images, and tables) for easy reading by agents.
 * @param doc Document to render.
 * @param options Optional tab selector.
 * @returns Markdown string.
 */
export function toMarkdown(doc: Readonly<Document>, options: Readonly<TabFilterOptions> = {}): string {
    const tabs = selectTabs(doc, options.tabId);
    const sections: string[] = [];
    for (const tab of tabs) {
        const md = tabToMarkdown(tab.documentTab);
        if (tabs.length > 1 && tab.tabProperties.title.length > 0) {
            sections.push("<!-- tab: " + tab.tabProperties.title + " (" + tab.tabProperties.tabId + ") -->\n\n" + md);
        } else {
            sections.push(md);
        }
    }
    return sections.join("\n\n---\n\n");
}

/**
 * Extract all top-level tables from one tab or the entire document, including cell indices.
 * @param doc Document to inspect.
 * @param options Optional tab selector (`tabId`).
 * @returns Array of extracted tables with cell text and UTF-16 ranges.
 */
export function extractTables(doc: Readonly<Document>, options: Readonly<TabFilterOptions> = {}): ExtractedTable[] {
    const tabs = selectTabs(doc, options.tabId);
    const out: ExtractedTable[] = [];
    for (const tab of tabs) {
        collectTables(tab.documentTab.body.content, tab.tabProperties.tabId, out);
    }
    return out;
}

/**
 * Find every exact UTF-16 range matching `query`, including matches that span
 * multiple differently styled text runs within the same paragraph.
 * @param doc Document to search.
 * @param query Non-empty substring to locate.
 * @param options Optional tab filter, `matchCase` (default `true`), and `includeHeadersFooters`.
 * @returns Exact UTF-16 matches ready to pass into `batchUpdate`.
 */
export function findText(doc: Readonly<Document>, query: string, options: Readonly<FindTextOptions> = {}): TextMatch[] {
    if (query.length === 0) return [];
    const matchCase = options.matchCase !== false;
    const tabs = selectTabs(doc, options.tabId);
    const out: TextMatch[] = [];
    for (const tab of tabs) {
        const tabId = tab.tabProperties.tabId;
        searchElements(tab.documentTab.body.content, query, matchCase, tabId, "", out);
        if (options.includeHeadersFooters === true) {
            for (const seg of tab.documentTab.segments.values()) {
                searchElements(seg.content, query, matchCase, tabId, seg.id, out);
            }
        }
    }
    return out;
}

/**
 * Resolve the anchored UTF-16 ranges for a comment thread (or raw `anchorId`)
 * across all tabs of a document fetched with `includeComments: true`.
 * Anchored threads returned by `getDocument(..., { includeComments: true })`
 * also carry these ranges directly on `comment.ranges`.
 * @param doc Document returned by `getDocument(..., { includeComments: true })`.
 * @param anchorIdOrComment Either a `CommentThread` or its `anchorId` string.
 * @returns Anchored `DocRange` entries with `tabId` populated, or `[]` when unanchored/not found.
 */
export function getCommentRanges(doc: Readonly<Document>, anchorIdOrComment: string | Readonly<CommentThread>): DocRange[] {
    const anchorId = typeof anchorIdOrComment === "string" ? anchorIdOrComment : anchorIdOrComment.anchorId;
    if (anchorId.length === 0) return [];
    const out: DocRange[] = [];
    for (const tab of flattenTabList(doc.tabs)) {
        appendTabAnchorRanges(tab, anchorId, out);
    }
    return out;
}

// Package-internal helper shared with `parseDocument` (not re-exported from `lib.ts`).
// Flattens tabs and indexes comment anchors once per document parse (`O(tabs + anchors + comments)`).
export function populateCommentRanges(tabs: Tab[], comments: CommentThread[]): void {
    if (comments.length === 0) return;
    const byAnchorId = new Map<string, DocRange[]>();
    for (const tab of flattenTabList(tabs)) {
        const tabId = tab.tabProperties.tabId;
        for (const [anchorId, anchor] of tab.documentTab.commentAnchors.entries()) {
            let bucket = byAnchorId.get(anchorId);
            for (const range of anchor.ranges) {
                if (bucket === undefined) {
                    bucket = [];
                    byAnchorId.set(anchorId, bucket);
                }
                bucket.push(cloneDocRangeWithTab(range, tabId));
            }
        }
    }
    for (const comment of comments) {
        if (comment.anchorId.length === 0) continue;
        const resolved = byAnchorId.get(comment.anchorId);
        if (resolved !== undefined && resolved.length > 0) {
            comment.ranges = resolved.map((r) => ({
                startIndex: r.startIndex,
                endIndex: r.endIndex,
                segmentId: r.segmentId,
                tabId: r.tabId,
            }));
        }
    }
}

// ---------------------------------------------------------------------------
// Tab helpers
// ---------------------------------------------------------------------------

function flattenTabList(tabs: Tab[]): Tab[] {
    const out: Tab[] = [];
    for (const tab of tabs) {
        collectTabs(tab, out);
    }
    return out;
}

function appendTabAnchorRanges(tab: Tab, anchorId: string, out: DocRange[]): void {
    const anchor = tab.documentTab.commentAnchors.get(anchorId);
    if (anchor === undefined) return;
    const tabId = tab.tabProperties.tabId;
    for (const range of anchor.ranges) {
        out.push(cloneDocRangeWithTab(range, tabId));
    }
}

function cloneDocRangeWithTab(range: DocRange, fallbackTabId: string): DocRange {
    return {
        startIndex: range.startIndex,
        endIndex: range.endIndex,
        segmentId: range.segmentId,
        tabId: range.tabId !== undefined && range.tabId.length > 0
            ? range.tabId
            : (fallbackTabId.length > 0 ? fallbackTabId : undefined),
    };
}

function collectTabs(tab: Tab, out: Tab[]): void {
    out.push(tab);
    for (const child of tab.childTabs) {
        collectTabs(child, out);
    }
}

function selectTabs(doc: Readonly<Document>, tabId: string | undefined): Tab[] {
    if (tabId !== undefined && tabId.length > 0) {
        const found = getTab(doc, tabId);
        return found !== null ? [found] : [];
    }
    return flattenTabs(doc);
}

// ---------------------------------------------------------------------------
// Plain text helpers
// ---------------------------------------------------------------------------

function elementsPlainText(elements: StructuralElement[]): string {
    let out = "";
    for (const el of elements) {
        if (el.kind === "paragraph") {
            out += paragraphPlainText(el.paragraph);
        } else if (el.kind === "table") {
            for (const row of el.table.tableRows) {
                const cells: string[] = [];
                for (const cell of row.tableCells) {
                    cells.push(cellPlainText(cell.content).trim());
                }
                out += cells.join("\t") + "\n";
            }
        } else if (el.kind === "tableOfContents") {
            for (const entry of el.tableOfContents.entries) {
                if (entry.text.length > 0) out += entry.text + "\n";
            }
        }
    }
    return out;
}

function cellPlainText(paragraphs: ParagraphBlockElement[]): string {
    let out = "";
    for (const p of paragraphs) {
        out += paragraphPlainText(p.paragraph);
    }
    return out;
}

function paragraphPlainText(p: Paragraph): string {
    let out = "";
    for (const part of p.elements) {
        out += paragraphElementPlainText(part);
    }
    return out;
}

function paragraphElementPlainText(el: ParagraphElement): string {
    const c = el.content;
    switch (c.kind) {
        case "textRun":
            return c.text;
        case "person":
            return c.name.length > 0 ? c.name : c.email;
        case "richLink":
            return c.title.length > 0 ? c.title : c.uri;
        case "date":
            return c.displayText;
        case "horizontalRule":
            return "\n---\n";
        case "pageBreak":
            return "\n";
        default:
            return "";
    }
}

// ---------------------------------------------------------------------------
// Markdown helpers
// ---------------------------------------------------------------------------

function tabToMarkdown(tab: DocumentTab): string {
    const blocks: string[] = [];
    let listLines: string[] = [];
    const flushList = (): void => {
        if (listLines.length > 0) {
            blocks.push(listLines.join("\n"));
            listLines = [];
        }
    };

    for (const el of tab.body.content) {
        if (el.kind === "paragraph") {
            const p = el.paragraph;
            const inline = paragraphInlineMarkdown(p, tab);
            if (p.bullet !== undefined) {
                const indent = "  ".repeat(p.bullet.nestingLevel);
                listLines.push(indent + listMarker(tab, p.bullet) + inline.trim());
                continue;
            }
            flushList();
            const trimmed = inline.trim();
            if (trimmed.length === 0) continue;
            blocks.push(headingPrefix(p.paragraphStyle.namedStyleType) + trimmed);
        } else if (el.kind === "table") {
            flushList();
            const md = tableToMarkdown(el.table, tab);
            if (md.length > 0) blocks.push(md);
        } else if (el.kind === "tableOfContents") {
            flushList();
            const tocLines: string[] = [];
            for (const entry of el.tableOfContents.entries) {
                if (entry.text.length > 0) tocLines.push("- " + entry.text);
            }
            if (tocLines.length > 0) blocks.push(tocLines.join("\n"));
        }
    }
    flushList();
    return blocks.join("\n\n");
}

function tableToMarkdown(table: Table, tab: DocumentTab): string {
    if (table.tableRows.length === 0) return "";
    const renderedRows: string[][] = [];
    for (const row of table.tableRows) {
        const cells: string[] = [];
        for (const cell of row.tableCells) {
            const parts: string[] = [];
            for (const p of cell.content) {
                const line = paragraphInlineMarkdown(p.paragraph, tab).trim();
                if (line.length > 0) parts.push(line);
            }
            cells.push(parts.join(" ").replaceAll("|", "\\|"));
        }
        renderedRows.push(cells);
    }
    const cols = renderedRows[0].length;
    const lines: string[] = [];
    lines.push("| " + renderedRows[0].join(" | ") + " |");
    const sep: string[] = [];
    for (let c = 0; c < cols; c += 1) sep.push("---");
    lines.push("| " + sep.join(" | ") + " |");
    for (let r = 1; r < renderedRows.length; r += 1) {
        lines.push("| " + renderedRows[r].join(" | ") + " |");
    }
    return lines.join("\n");
}

function listMarker(tab: DocumentTab, bullet: Bullet): string {
    const list = tab.lists.get(bullet.listId);
    if (list === undefined || bullet.nestingLevel >= list.nestingLevels.length) return "- ";
    const level = list.nestingLevels[bullet.nestingLevel];
    const glyphType = level.glyphType ?? "";
    if (
        glyphType === "DECIMAL"
        || glyphType === "ZERO_DECIMAL"
        || glyphType === "UPPER_ALPHA"
        || glyphType === "ALPHA"
        || glyphType === "UPPER_ROMAN"
        || glyphType === "ROMAN"
    ) {
        return "1. ";
    }
    if (level.glyphSymbol === "\u2610") return "- [ ] ";
    return "- ";
}

function headingPrefix(namedStyle: string | undefined): string {
    if (namedStyle === "TITLE" || namedStyle === "HEADING_1") return "# ";
    if (namedStyle === "SUBTITLE" || namedStyle === "HEADING_2") return "## ";
    if (namedStyle === "HEADING_3") return "### ";
    if (namedStyle === "HEADING_4") return "#### ";
    if (namedStyle === "HEADING_5") return "##### ";
    if (namedStyle === "HEADING_6") return "###### ";
    return "";
}

function paragraphInlineMarkdown(p: Paragraph, tab: DocumentTab): string {
    let line = "";
    for (const el of p.elements) {
        const c = el.content;
        if (c.kind === "textRun") {
            line += formatTextRunMarkdown(c.text, el);
        } else if (c.kind === "inlineObject") {
            const obj = tab.inlineObjects.get(c.inlineObjectId);
            const alt = obj !== undefined && obj.embeddedObject.title.length > 0 ? obj.embeddedObject.title : "image";
            const uri = obj !== undefined ? (obj.embeddedObject.contentUri || obj.embeddedObject.sourceUri) : "";
            line += uri.length > 0 ? "![" + alt + "](" + uri + ")" : "![" + alt + "]()";
        } else if (c.kind === "person") {
            const label = c.name.length > 0 ? c.name : c.email;
            line += "@" + label;
        } else if (c.kind === "richLink") {
            const title = c.title.length > 0 ? c.title : c.uri;
            line += "[" + title + "](" + c.uri + ")";
        } else if (c.kind === "date") {
            line += c.displayText;
        } else if (c.kind === "footnoteReference") {
            line += "[^" + (c.footnoteNumber.length > 0 ? c.footnoteNumber : c.footnoteId) + "]";
        } else if (c.kind === "horizontalRule") {
            line += "---";
        }
    }
    return line;
}

function formatTextRunMarkdown(rawText: string, el: ParagraphElement): string {
    const style = el.textStyle;
    const trimmedTrailing = rawText.endsWith("\n") ? rawText.slice(0, -1) : rawText;
    if (trimmedTrailing.length === 0) return "";
    // Preserve leading/trailing whitespace outside emphasis markers so Markdown stays valid.
    let lead = 0;
    while (lead < trimmedTrailing.length && trimmedTrailing[lead] === " ") lead += 1;
    let trail = trimmedTrailing.length;
    while (trail > lead && trimmedTrailing[trail - 1] === " ") trail -= 1;
    let core = trimmedTrailing.slice(lead, trail);
    if (core.length === 0) return trimmedTrailing;

    const font = style.weightedFontFamily?.fontFamily.toLowerCase() ?? "";
    const isMono = font.includes("mono") || font === "courier new" || font === "consolas";
    if (isMono) {
        core = wrapInlineCode(core);
    } else {
        if (style.bold === true && style.italic === true) core = "***" + core + "***";
        else if (style.bold === true) core = "**" + core + "**";
        else if (style.italic === true) core = "*" + core + "*";
        if (style.strikethrough === true) core = "~~" + core + "~~";
    }
    if (style.link !== undefined && style.link.kind === "url") {
        core = "[" + core + "](" + style.link.url + ")";
    }
    return trimmedTrailing.slice(0, lead) + core + trimmedTrailing.slice(trail);
}

function wrapInlineCode(code: string): string {
    let maxRun = 0;
    let current = 0;
    for (let i = 0; i < code.length; i += 1) {
        if (code[i] === "`") {
            current += 1;
            if (current > maxRun) maxRun = current;
        } else {
            current = 0;
        }
    }
    const fence = "`".repeat(maxRun + 1);
    const pad = code.startsWith("`") || code.endsWith("`") ? " " : "";
    return fence + pad + code + pad + fence;
}

// ---------------------------------------------------------------------------
// Table extraction helpers
// ---------------------------------------------------------------------------

function collectTables(elements: StructuralElement[], tabId: string, out: ExtractedTable[]): void {
    for (const el of elements) {
        if (el.kind !== "table") continue;
        const cells: ExtractedTableCell[][] = [];
        for (const row of el.table.tableRows) {
            const rowCells: ExtractedTableCell[] = [];
            for (const cell of row.tableCells) {
                rowCells.push({
                    text: cellPlainText(cell.content).trim(),
                    startIndex: cell.startIndex,
                    endIndex: cell.endIndex,
                    contentStartIndex: firstCellContentIndex(cell.content, cell.startIndex),
                    rowSpan: cell.tableCellStyle.rowSpan ?? 1,
                    columnSpan: cell.tableCellStyle.columnSpan ?? 1,
                });
            }
            cells.push(rowCells);
        }
        out.push({
            startIndex: el.startIndex,
            endIndex: el.endIndex,
            tabId: tabId,
            rows: el.table.rows,
            columns: el.table.columns,
            cells: cells,
        });
    }
}

function firstCellContentIndex(content: ParagraphBlockElement[], fallback: number): number {
    return content.length > 0 ? content[0].startIndex : fallback;
}

// ---------------------------------------------------------------------------
// Exact UTF-16 text search helpers
// ---------------------------------------------------------------------------

function searchElements(
    elements: StructuralElement[],
    query: string,
    matchCase: boolean,
    tabId: string,
    segmentId: string,
    out: TextMatch[],
): void {
    for (const el of elements) {
        if (el.kind === "paragraph") {
            searchParagraph(el.paragraph, query, matchCase, tabId, segmentId, out);
        } else if (el.kind === "table") {
            for (const row of el.table.tableRows) {
                for (const cell of row.tableCells) {
                    for (const p of cell.content) {
                        searchParagraph(p.paragraph, query, matchCase, tabId, segmentId, out);
                    }
                }
            }
        }
    }
}

function searchParagraph(
    p: Paragraph,
    needle: string,
    matchCase: boolean,
    tabId: string,
    segmentId: string,
    out: TextMatch[],
): void {
    let combined = "";
    const charIndices: number[] = [];
    for (const el of p.elements) {
        const c = el.content;
        if (c.kind !== "textRun") continue;
        if (c.text.length === 0) continue;
        const text = c.text;
        combined += text;
        for (let i = 0; i < text.length; i += 1) {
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
                (found > 0 && toSrcStart[found] === toSrcStart[found - 1]) ||
                (endPos < toSrcStart.length && toSrcStart[endPos] === toSrcStart[endPos - 1])
            )
        ) {
            offset = found + 1;
            continue;
        }
        const srcStart = toSrcStart.length > 0 ? toSrcStart[found] : found;
        const srcEnd = toSrcEnd.length > 0 ? toSrcEnd[endPos - 1] : endPos;
        if (
            toSrcStart.length === 0 && (
                splitsSurrogatePair(combined, srcStart) ||
                splitsSurrogatePair(combined, srcEnd)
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
            out.push({
                text: combined.slice(srcStart, srcEnd),
                startIndex: charIndices[srcStart],
                endIndex: charIndices[srcLast] + 1,
                tabId: tabId,
                segmentId: segmentId,
            });
            offset = endPos;
        } else {
            offset = found + 1;
        }
    }
}

// For case-insensitive search, lowercase per Unicode code point (preserving astral surrogate
// pairs), fold Greek final sigma (`ς` -> `σ`) so substring matching is independent of word
// boundaries and adjacent inline objects, and map every lowercased code unit back to its
// source code point span `[toSrcStart, toSrcEnd)`.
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
