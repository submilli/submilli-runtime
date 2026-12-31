import { validationError } from "./errors";
import { getTab } from "./helpers";
import {
    validateColorHex,
    validateFinitePt,
    validateImageUri,
    validateParagraphStylePatch,
    validateTextStylePatch,
} from "./request";
import {
    BatchUpdateResult,
    BulletGlyphPreset,
    DocBlock,
    DocLocation,
    DocUpdate,
    Document,
    IndexLocation,
    InlineContent,
    ListItem,
    NamedStyleType,
    ParagraphStylePatch,
    StructuralElement,
    Tab,
    TableBlock,
    TableBlockElement,
    TextSpan,
    TextStylePatch,
    WriteBlocksResult,
} from "./types";

export interface BlockRunner {
    readDoc: () => Document;
    sendBatch: (updates: DocUpdate[], tabId: string | undefined, requiredRevisionId: string | undefined) => BatchUpdateResult;
}

interface FlatListItem {
    content: InlineContent;
    level: number;
}

interface SpanStyleRecord {
    start: number;
    end: number;
    style: TextStylePatch;
}

interface ParagraphStyleRecord {
    start: number;
    end: number;
    style: ParagraphStylePatch;
}

interface ListRangeRecord {
    start: number;
    end: number;
    preset: BulletGlyphPreset;
}

interface SegmentInfo {
    endIndex: number;
    lastParagraphEmpty: boolean;
    lastParagraphHasBullet: boolean;
}

const DEFAULT_HEADER_BG = "#f1f3f4";
const CODE_FONT = "Roboto Mono";
const CODE_BG = "#f1f3f4";

// ---------------------------------------------------------------------------
// Public entry points (helpers below callers)
// ---------------------------------------------------------------------------

export function validateBlocks(blocks: readonly Readonly<DocBlock>[]): void {
    if (blocks.length === 0) {
        throw validationError("empty_blocks", "blocks cannot be empty");
    }
    for (const block of blocks) {
        if (block.kind === "heading") {
            if (block.level < 1 || block.level > 6 || !Number.isSafeInteger(block.level)) {
                throw validationError("invalid_input", "heading.level must be an integer 1..6");
            }
            validateInlineContent(block.content);
            const style = block.style;
            if (style !== undefined) validateParagraphStylePatch(style);
        } else if (block.kind === "title" || block.kind === "subtitle" || block.kind === "paragraph") {
            validateInlineContent(block.content);
            const style = block.style;
            if (style !== undefined) validateParagraphStylePatch(style);
        } else if (block.kind === "bulletList" || block.kind === "numberedList" || block.kind === "checklist") {
            if (block.items.length === 0) {
                throw validationError("invalid_input", block.kind + ".items cannot be empty");
            }
            const flat: FlatListItem[] = [];
            flattenListItems(block.items, 0, flat);
            for (const item of flat) validateInlineContent(item.content);
        } else if (block.kind === "table") {
            const headers = block.headers;
            const totalRows = (headers !== undefined ? 1 : 0) + block.rows.length;
            if (totalRows < 1) {
                throw validationError("invalid_input", "table must have at least one header or data row");
            }
            const cols = headers !== undefined ? headers.length : (block.rows.length > 0 ? block.rows[0].length : 0);
            if (cols < 1) {
                throw validationError("invalid_input", "table must have at least one column");
            }
            if (headers !== undefined) {
                if (block.pinHeaderRow === true && block.rows.length === 0) {
                    throw validationError("invalid_input", "table.pinHeaderRow cannot be true when rows is empty");
                }
                const headerBg = block.headerBackground;
                if (headerBg !== undefined) {
                    validateColorHex(headerBg, "table.headerBackground");
                }
                for (const cell of headers) validateInlineContent(cell);
            }
            for (const row of block.rows) {
                if (row.length !== cols) {
                    throw validationError("invalid_input", "every table row must have " + cols.toString() + " columns");
                }
                for (const cell of row) validateInlineContent(cell);
            }
        } else if (block.kind === "image") {
            validateImageUri(block.uri);
            const widthPt = block.widthPt;
            const heightPt = block.heightPt;
            if (widthPt !== undefined) validateFinitePt(widthPt, "image.widthPt");
            if (heightPt !== undefined) validateFinitePt(heightPt, "image.heightPt");
        }
    }
}

export function executeWriteBlocks(
    runner: BlockRunner,
    blocks: readonly Readonly<DocBlock>[],
    location: Readonly<DocLocation>,
    defaultTabId: string | undefined,
    requiredRevisionId: string | undefined,
): WriteBlocksResult {
    validateBlocks(blocks);
    const segmentId = location.segmentId;
    const isBody = segmentId === undefined || segmentId.length === 0;
    const isEnd = "endOfSegment" in location && location.endOfSegment === true;
    let explicitIndex = 0;
    if (!isEnd) {
        explicitIndex = (location as IndexLocation).index;
        const minIndex = isBody ? 1 : 0;
        if (!Number.isSafeInteger(explicitIndex) || explicitIndex < minIndex) {
            throw validationError(
                "invalid_input",
                isBody
                    ? "location.index must be an integer >= 1 in the document body"
                    : "location.index must be a non-negative integer",
            );
        }
    }
    const requestedTabId = location.tabId !== undefined ? location.tabId : defaultTabId;

    let doc = runner.readDoc();
    const initialTab = resolveTab(doc, requestedTabId);
    const tabId = initialTab.tabProperties.tabId.length > 0 ? initialTab.tabProperties.tabId : requestedTabId;
    const initialElements = segmentElements(initialTab, segmentId);

    let cursor = isBody ? 1 : 0;
    let prependNewline = false;
    let clearInheritedBullets = false;
    if (isEnd) {
        const info = inspectSegmentEnd(initialElements, isBody);
        cursor = info.endIndex;
        prependNewline = !info.lastParagraphEmpty;
        clearInheritedBullets = info.lastParagraphHasBullet;
    } else {
        cursor = explicitIndex;
        clearInheritedBullets = paragraphAtIndexHasBullet(initialElements, cursor);
    }

    const state: WriteState = {
        documentId: doc.documentId,
        lastRevision: doc.revisionId,
        nextRevision: requiredRevisionId,
        lockRevisions: requiredRevisionId !== undefined && requiredRevisionId.length > 0,
        requestsSent: 0,
    };

    let i = 0;
    while (i < blocks.length) {
        const current = blocks[i];
        if (isTextualBlock(current)) {
            const chunk: Readonly<DocBlock>[] = [];
            while (i < blocks.length && isTextualBlock(blocks[i])) {
                chunk.push(blocks[i]);
                i += 1;
            }
            const compiled = compileTextChunk(
                chunk,
                cursor,
                prependNewline,
                clearInheritedBullets,
                isEnd,
                segmentId,
                tabId,
            );
            submitBatch(runner, state, compiled.updates, tabId, undefined);
            cursor = compiled.insertedEndIndex;
            prependNewline = false;
            // On `isEnd`, `compileTextChunk` cleared any inherited bullet on the trailing sentinel
            // and `createParagraphBullets` stops strictly before it. On explicit-index inserts,
            // `cursor` stays inside the split tail of the original paragraph so its bullet state persists.
            if (isEnd) {
                clearInheritedBullets = false;
            }
            continue;
        }

        if (current.kind === "table") {
            const totalRows = (current.headers !== undefined ? 1 : 0) + current.rows.length;
            const cols = current.headers !== undefined ? current.headers.length : current.rows[0].length;
            const beforeTab = resolveTab(doc, tabId);
            const beforeTables = listTables(segmentElements(beforeTab, segmentId));

            submitBatch(
                runner,
                state,
                [{ kind: "insertTable", location: { index: cursor, segmentId: segmentId, tabId: tabId }, rows: totalRows, columns: cols }],
                tabId,
                undefined,
            );

            // Re-read to discover the server-assigned cell indices for the newly inserted table,
            // and lock population to that snapshot's revisionId so concurrent edits cannot shift indices.
            doc = runner.readDoc();
            const afterTab = resolveTab(doc, tabId);
            const afterTables = listTables(segmentElements(afterTab, segmentId));
            let targetTable: TableBlockElement | null = null;
            for (const candidate of afterTables) {
                if (candidate.startIndex >= cursor) {
                    targetTable = candidate;
                    break;
                }
            }
            if (targetTable === null && afterTables.length > beforeTables.length) {
                targetTable = afterTables[afterTables.length - 1];
            }
            if (targetTable !== null) {
                const popUpdates = buildTablePopulateUpdates(targetTable, current, segmentId, tabId);
                if (popUpdates.length > 0) {
                    submitBatch(runner, state, popUpdates, tabId, doc.revisionId.length > 0 ? doc.revisionId : undefined);
                }
                if (i + 1 < blocks.length) {
                    doc = runner.readDoc();
                    const nextTab = resolveTab(doc, tabId);
                    const nextEls = segmentElements(nextTab, segmentId);
                    if (isEnd) {
                        const info = inspectSegmentEnd(nextEls, isBody);
                        cursor = info.endIndex;
                        prependNewline = !info.lastParagraphEmpty;
                        clearInheritedBullets = info.lastParagraphHasBullet;
                    } else {
                        const updatedTables = listTables(nextEls);
                        let moved = false;
                        for (const t of updatedTables) {
                            if (t.startIndex >= targetTable.startIndex) {
                                cursor = t.endIndex;
                                moved = true;
                                break;
                            }
                        }
                        if (!moved) cursor = inspectSegmentEnd(nextEls, isBody).endIndex;
                        prependNewline = false;
                        clearInheritedBullets = paragraphAtIndexHasBullet(nextEls, cursor);
                    }
                }
            }
            i += 1;
            continue;
        }

        // Single-element structural blocks: image, pageBreak, sectionBreak.
        const singleUpdates: DocUpdate[] = [];
        if (prependNewline) {
            singleUpdates.push({ kind: "insertText", location: { index: cursor, segmentId: segmentId, tabId: tabId }, text: "\n" });
            cursor += 1;
            prependNewline = false;
        }
        if (current.kind === "image") {
            singleUpdates.push({
                kind: "insertInlineImage",
                location: { index: cursor, segmentId: segmentId, tabId: tabId },
                uri: current.uri,
                widthPt: current.widthPt,
                heightPt: current.heightPt,
            });
            singleUpdates.push({
                kind: "insertText",
                location: { index: cursor + 1, segmentId: segmentId, tabId: tabId },
                text: "\n",
            });
        } else if (current.kind === "pageBreak") {
            singleUpdates.push({
                kind: "insertPageBreak",
                location: { index: cursor, segmentId: segmentId, tabId: tabId },
            });
        } else if (current.kind === "sectionBreak") {
            singleUpdates.push({
                kind: "insertSectionBreak",
                location: { index: cursor, segmentId: segmentId, tabId: tabId },
                sectionType: current.sectionType ?? "NEXT_PAGE",
            });
        }
        if (clearInheritedBullets) {
            // `insertSectionBreak` places `\n` at `cursor` and the break at `cursor + 1`, so stop
            // before the break element; `image` + `\n` and `insertPageBreak` occupy `[cursor, cursor + 2)`.
            const clearEnd = current.kind === "sectionBreak" ? cursor + 1 : cursor + 2;
            singleUpdates.push({
                kind: "deleteParagraphBullets",
                range: { startIndex: cursor, endIndex: clearEnd, segmentId: segmentId, tabId: tabId },
            });
            if (isEnd) {
                singleUpdates.push({
                    kind: "deleteParagraphBullets",
                    range: { startIndex: cursor + 2, endIndex: cursor + 2, segmentId: segmentId, tabId: tabId },
                });
            }
        }
        submitBatch(runner, state, singleUpdates, tabId, undefined);

        if (i + 1 < blocks.length) {
            if (isEnd) {
                doc = runner.readDoc();
                const nextTab = resolveTab(doc, tabId);
                const info = inspectSegmentEnd(segmentElements(nextTab, segmentId), isBody);
                cursor = info.endIndex;
                prependNewline = !info.lastParagraphEmpty;
                clearInheritedBullets = info.lastParagraphHasBullet;
            } else {
                // `image` + `\n`, `insertPageBreak` (break + `\n`), and `insertSectionBreak`
                // (`\n` + break) each advance the explicit insertion index by 2 UTF-16 units;
                // `cursor` remains inside the split remainder of the original paragraph so
                // `clearInheritedBullets` persists across the break.
                cursor += 2;
            }
        }
        i += 1;
    }

    return {
        documentId: state.documentId,
        revisionId: state.lastRevision,
        requestsSent: state.requestsSent,
    };
}

interface WriteState {
    documentId: string;
    lastRevision: string;
    nextRevision: string | undefined;
    lockRevisions: boolean;
    requestsSent: number;
}

function submitBatch(
    runner: BlockRunner,
    state: WriteState,
    updates: DocUpdate[],
    tabId: string | undefined,
    explicitRevision: string | undefined,
): void {
    const rev = explicitRevision !== undefined ? explicitRevision : state.nextRevision;
    const res = runner.sendBatch(updates, tabId, rev);
    if (res.documentId.length > 0) state.documentId = res.documentId;
    if (res.revisionId.length > 0) state.lastRevision = res.revisionId;
    state.nextRevision = state.lockRevisions && state.lastRevision.length > 0 ? state.lastRevision : undefined;
    state.requestsSent += updates.length;
}

// ---------------------------------------------------------------------------
// Inline content, validation, and list helpers
// ---------------------------------------------------------------------------

function validateInlineContent(content: InlineContent): void {
    const spans = normalizeSpans(content);
    for (const span of spans) {
        const patch = spanToTextStyle(span, false);
        if (patch !== null) validateTextStylePatch(patch);
    }
}

function normalizeSpans(content: InlineContent): readonly Readonly<TextSpan>[] {
    if (typeof content === "string") return [{ text: content }];
    return content;
}

function spanToTextStyle(span: Readonly<TextSpan>, forceBold: boolean): TextStylePatch | null {
    const patch: TextStylePatch = {};
    let hasAny = false;
    if (forceBold || span.bold !== undefined) {
        patch.bold = forceBold ? true : span.bold;
        hasAny = true;
    }
    if (span.italic !== undefined) { patch.italic = span.italic; hasAny = true; }
    if (span.underline !== undefined) { patch.underline = span.underline; hasAny = true; }
    if (span.strikethrough !== undefined) { patch.strikethrough = span.strikethrough; hasAny = true; }
    if (span.code === true) {
        patch.fontFamily = span.fontFamily ?? CODE_FONT;
        patch.backgroundColor = span.backgroundColor ?? CODE_BG;
        hasAny = true;
    } else {
        if (span.fontFamily !== undefined) { patch.fontFamily = span.fontFamily; hasAny = true; }
        if (span.backgroundColor !== undefined) { patch.backgroundColor = span.backgroundColor; hasAny = true; }
    }
    if (span.foregroundColor !== undefined) { patch.foregroundColor = span.foregroundColor; hasAny = true; }
    if (span.fontSizePt !== undefined) { patch.fontSizePt = span.fontSizePt; hasAny = true; }
    if (span.link !== undefined) { patch.link = span.link; hasAny = true; }
    return hasAny ? patch : null;
}

function flattenListItems(items: readonly Readonly<ListItem>[], baseLevel: number, out: FlatListItem[]): void {
    for (const item of items) {
        const level = item.nestingLevel !== undefined ? item.nestingLevel : baseLevel;
        if (!Number.isSafeInteger(level) || level < 0 || level > 8) {
            throw validationError("invalid_input", "list item nestingLevel must be an integer 0..8");
        }
        out.push({ content: item.content, level: level });
        if (item.children !== undefined && item.children.length > 0) {
            flattenListItems(item.children, level + 1, out);
        }
    }
}

// ---------------------------------------------------------------------------
// Segment inspection helpers
// ---------------------------------------------------------------------------

function resolveTab(doc: Document, tabId: string | undefined): Tab {
    if (tabId !== undefined && tabId.length > 0) {
        const found = getTab(doc, tabId);
        if (found === null) {
            throw validationError("tab_not_found", "Tab not found: " + JSON.stringify(tabId));
        }
        return found;
    }
    if (doc.tabs.length === 0) {
        throw validationError("tab_not_found", "Document has no tabs");
    }
    return doc.tabs[0];
}

function segmentElements(tab: Tab, segmentId: string | undefined): StructuralElement[] {
    if (segmentId === undefined || segmentId.length === 0) return tab.documentTab.body.content;
    const seg = tab.documentTab.segments.get(segmentId);
    if (seg !== undefined) return seg.content;
    throw validationError("segment_not_found", "Segment not found in tab: " + JSON.stringify(segmentId));
}

function inspectSegmentEnd(elements: StructuralElement[], isBody: boolean): SegmentInfo {
    const minIndex = isBody ? 1 : 0;
    if (elements.length === 0) {
        return { endIndex: minIndex, lastParagraphEmpty: true, lastParagraphHasBullet: false };
    }
    const last = elements[elements.length - 1];
    const endIndex = Math.max(minIndex, last.endIndex - 1);
    if (last.kind === "paragraph") {
        const els = last.paragraph.elements;
        const hasBullet = last.paragraph.bullet !== undefined;
        if (els.length === 1 && els[0].content.kind === "textRun" && els[0].content.text === "\n") {
            return { endIndex: endIndex, lastParagraphEmpty: true, lastParagraphHasBullet: hasBullet };
        }
        return { endIndex: endIndex, lastParagraphEmpty: false, lastParagraphHasBullet: hasBullet };
    }
    return { endIndex: endIndex, lastParagraphEmpty: false, lastParagraphHasBullet: false };
}

function paragraphAtIndexHasBullet(elements: StructuralElement[], index: number): boolean {
    for (const el of elements) {
        if (el.kind === "paragraph" && index >= el.startIndex && index < el.endIndex) {
            return el.paragraph.bullet !== undefined;
        }
        if (el.kind === "table" && index >= el.startIndex && index < el.endIndex) {
            for (const row of el.table.tableRows) {
                for (const cell of row.tableCells) {
                    for (const p of cell.content) {
                        if (index >= p.startIndex && index < p.endIndex) {
                            return p.paragraph.bullet !== undefined;
                        }
                    }
                }
            }
        }
    }
    return false;
}

function listTables(elements: StructuralElement[]): TableBlockElement[] {
    const out: TableBlockElement[] = [];
    for (const el of elements) {
        if (el.kind === "table") out.push(el);
    }
    return out;
}

// ---------------------------------------------------------------------------
// Compilation of contiguous text/list blocks
// ---------------------------------------------------------------------------

function isTextualBlock(block: Readonly<DocBlock>): boolean {
    return block.kind === "heading"
        || block.kind === "title"
        || block.kind === "subtitle"
        || block.kind === "paragraph"
        || block.kind === "bulletList"
        || block.kind === "numberedList"
        || block.kind === "checklist";
}

function compileTextChunk(
    blocks: readonly Readonly<DocBlock>[],
    startIndex: number,
    prependNewline: boolean,
    clearInheritedBullets: boolean,
    clearTrailingSentinel: boolean,
    segmentId: string | undefined,
    tabId: string | undefined,
): { updates: DocUpdate[]; insertedEndIndex: number } {
    let text = prependNewline ? "\n" : "";
    let cursor = startIndex + text.length;
    const paraStyles: ParagraphStyleRecord[] = [];
    const spanStyles: SpanStyleRecord[] = [];
    const listRanges: ListRangeRecord[] = [];
    let strippedTabs = 0;

    const appendInlineParagraph = (
        content: InlineContent,
        style: ParagraphStylePatch,
        leadingTabs: number,
        isList: boolean,
    ): void => {
        const pStart = cursor;
        if (leadingTabs > 0) {
            const tabs = "\t".repeat(leadingTabs);
            text += tabs;
            cursor += tabs.length;
        }
        let paraBody = "";
        const spans = normalizeSpans(content);
        for (const span of spans) {
            if (span.text.length === 0) continue;
            // Normalize CRLF, standalone CR, and LF inside a single paragraph span so indices stay exact.
            const clean = span.text.replaceAll("\r\n", " ").replaceAll("\r", " ").replaceAll("\n", " ");
            const sStart = cursor;
            text += clean;
            paraBody += clean;
            cursor += clean.length;
            const stylePatch = spanToTextStyle(span, false);
            if (stylePatch !== null) {
                spanStyles.push({ start: sStart, end: cursor, style: stylePatch });
            }
        }
        if (isList) {
            // `createParagraphBullets` strips up to 8 leading `\t` chars per paragraph to set nesting.
            strippedTabs += Math.min(8, leadingTabs + countLeadingTabs(paraBody));
        }
        text += "\n";
        cursor += 1;
        paraStyles.push({ start: pStart, end: cursor, style: style });
    };

    for (const block of blocks) {
        if (block.kind === "heading") {
            appendInlineParagraph(block.content, copyParagraphStyle(block.style, headingNamedStyle(block.level)), 0, false);
        } else if (block.kind === "title") {
            appendInlineParagraph(block.content, copyParagraphStyle(block.style, "TITLE"), 0, false);
        } else if (block.kind === "subtitle") {
            appendInlineParagraph(block.content, copyParagraphStyle(block.style, "SUBTITLE"), 0, false);
        } else if (block.kind === "paragraph") {
            appendInlineParagraph(block.content, copyParagraphStyle(block.style, "NORMAL_TEXT"), 0, false);
        } else if (block.kind === "bulletList" || block.kind === "numberedList" || block.kind === "checklist") {
            const flat: FlatListItem[] = [];
            flattenListItems(block.items, 0, flat);
            const listStart = cursor;
            for (const item of flat) {
                appendInlineParagraph(item.content, { namedStyleType: "NORMAL_TEXT" }, item.level, true);
            }
            const preset: BulletGlyphPreset = block.kind === "checklist"
                ? "BULLET_CHECKBOX"
                : block.kind === "numberedList"
                    ? (block.preset ?? "NUMBERED_DECIMAL_ALPHA_ROMAN")
                    : (block.preset ?? "BULLET_DISC_CIRCLE_SQUARE");
            listRanges.push({ start: listStart, end: cursor, preset: preset });
        }
    }

    const updates: DocUpdate[] = [];
    const loc = { index: startIndex, segmentId: segmentId, tabId: tabId };
    updates.push({ kind: "insertText", location: loc, text: text });

    // Apply paragraph styles first while indices are exact.
    for (const p of paraStyles) {
        updates.push({
            kind: "updateParagraphStyle",
            range: { startIndex: p.start, endIndex: p.end, segmentId: segmentId, tabId: tabId },
            style: p.style,
        });
    }

    // Clear inherited bullets across all inserted paragraphs (including list blocks so
    // `createParagraphBullets` cleanly strips `\t` nesting tabs) and, when appending at
    // segment end, across the shifted empty sentinel paragraph at `cursor`.
    if (clearInheritedBullets && paraStyles.length > 0) {
        updates.push({
            kind: "deleteParagraphBullets",
            range: { startIndex: paraStyles[0].start, endIndex: cursor, segmentId: segmentId, tabId: tabId },
        });
        if (clearTrailingSentinel) {
            updates.push({
                kind: "deleteParagraphBullets",
                range: { startIndex: cursor, endIndex: cursor, segmentId: segmentId, tabId: tabId },
            });
        }
    }

    // Apply inline text styles while leading `\t` characters are still present.
    for (const s of spanStyles) {
        updates.push({
            kind: "updateTextStyle",
            range: { startIndex: s.start, endIndex: s.end, segmentId: segmentId, tabId: tabId },
            style: s.style,
        });
    }

    // Apply list bullets in reverse order so Google stripping leading `\t` chars for
    // nested items never shifts earlier list ranges.
    for (let i = listRanges.length - 1; i >= 0; i -= 1) {
        const lr = listRanges[i];
        updates.push({
            kind: "createParagraphBullets",
            range: { startIndex: lr.start, endIndex: lr.end, segmentId: segmentId, tabId: tabId },
            bulletPreset: lr.preset,
        });
    }

    return { updates: updates, insertedEndIndex: cursor - strippedTabs };
}

function headingNamedStyle(level: 1 | 2 | 3 | 4 | 5 | 6): NamedStyleType {
    if (level === 1) return "HEADING_1";
    if (level === 2) return "HEADING_2";
    if (level === 3) return "HEADING_3";
    if (level === 4) return "HEADING_4";
    if (level === 5) return "HEADING_5";
    return "HEADING_6";
}

function copyParagraphStyle(base: ParagraphStylePatch | undefined, namedStyleType: NamedStyleType): ParagraphStylePatch {
    const out: ParagraphStylePatch = {};
    if (base !== undefined) {
        if (base.alignment !== undefined) out.alignment = base.alignment;
        if (base.lineSpacing !== undefined) out.lineSpacing = base.lineSpacing;
        if (base.direction !== undefined) out.direction = base.direction;
        if (base.spacingMode !== undefined) out.spacingMode = base.spacingMode;
        if (base.spaceAbovePt !== undefined) out.spaceAbovePt = base.spaceAbovePt;
        if (base.spaceBelowPt !== undefined) out.spaceBelowPt = base.spaceBelowPt;
        if (base.borderBetween !== undefined) out.borderBetween = base.borderBetween;
        if (base.borderTop !== undefined) out.borderTop = base.borderTop;
        if (base.borderBottom !== undefined) out.borderBottom = base.borderBottom;
        if (base.borderLeft !== undefined) out.borderLeft = base.borderLeft;
        if (base.borderRight !== undefined) out.borderRight = base.borderRight;
        if (base.indentFirstLinePt !== undefined) out.indentFirstLinePt = base.indentFirstLinePt;
        if (base.indentStartPt !== undefined) out.indentStartPt = base.indentStartPt;
        if (base.indentEndPt !== undefined) out.indentEndPt = base.indentEndPt;
        if (base.keepLinesTogether !== undefined) out.keepLinesTogether = base.keepLinesTogether;
        if (base.keepWithNext !== undefined) out.keepWithNext = base.keepWithNext;
        if (base.avoidWidowAndOrphan !== undefined) out.avoidWidowAndOrphan = base.avoidWidowAndOrphan;
        if (base.shadingColor !== undefined) out.shadingColor = base.shadingColor;
        if (base.pageBreakBefore !== undefined) out.pageBreakBefore = base.pageBreakBefore;
    }
    out.namedStyleType = base !== undefined && base.namedStyleType !== undefined ? base.namedStyleType : namedStyleType;
    return out;
}

function countLeadingTabs(text: string): number {
    let count = 0;
    while (count < text.length && text[count] === "\t") count += 1;
    return count;
}

// ---------------------------------------------------------------------------
// Table population (2-step insert + reverse-order cell fill)
// ---------------------------------------------------------------------------

function buildTablePopulateUpdates(
    tableEl: TableBlockElement,
    block: Readonly<TableBlock>,
    segmentId: string | undefined,
    tabId: string | undefined,
): DocUpdate[] {
    const allRows: (readonly InlineContent[])[] = [];
    if (block.headers !== undefined) allRows.push(block.headers);
    for (const row of block.rows) allRows.push(row);

    const updates: DocUpdate[] = [];
    // Populate cells in reverse index order so earlier insertions never shift other cells' indices.
    for (let r = allRows.length - 1; r >= 0; r -= 1) {
        if (r >= tableEl.table.tableRows.length) continue;
        const row = tableEl.table.tableRows[r];
        const isHeader = block.headers !== undefined && r === 0;
        for (let c = allRows[r].length - 1; c >= 0; c -= 1) {
            if (c >= row.tableCells.length) continue;
            const cell = row.tableCells[c];
            const cellStart = cell.content.length > 0 ? cell.content[0].startIndex : cell.startIndex;
            const spans = normalizeSpans(allRows[r][c]);
            let cellText = "";
            const cellStyles: SpanStyleRecord[] = [];
            let pos = cellStart;
            for (const span of spans) {
                if (span.text.length === 0) continue;
                const clean = span.text.replaceAll("\r\n", "\n").replaceAll("\r", "\n");
                const sStart = pos;
                cellText += clean;
                pos += clean.length;
                const stylePatch = spanToTextStyle(span, isHeader);
                if (stylePatch !== null) {
                    cellStyles.push({ start: sStart, end: pos, style: stylePatch });
                }
            }
            if (cellText.length > 0) {
                updates.push({
                    kind: "insertText",
                    location: { index: cellStart, segmentId: segmentId, tabId: tabId },
                    text: cellText,
                });
                for (const s of cellStyles) {
                    updates.push({
                        kind: "updateTextStyle",
                        range: { startIndex: s.start, endIndex: s.end, segmentId: segmentId, tabId: tabId },
                        style: s.style,
                    });
                }
            }
        }
    }

    if (block.headers !== undefined) {
        const bg = block.headerBackground !== undefined ? block.headerBackground : DEFAULT_HEADER_BG;
        updates.push({
            kind: "updateTableCellStyle",
            tableRange: {
                tableCellLocation: {
                    tableStartLocation: { index: tableEl.startIndex, segmentId: segmentId, tabId: tabId },
                    rowIndex: 0,
                    columnIndex: 0,
                },
                rowSpan: 1,
                columnSpan: block.headers.length,
            },
            style: { backgroundColor: bg },
        });
        // Google Docs forbids pinning all rows of a table; default-pin only when body rows exist.
        if (block.pinHeaderRow !== false && block.rows.length > 0) {
            updates.push({
                kind: "pinTableHeaderRows",
                tableStartLocation: { index: tableEl.startIndex, segmentId: segmentId, tabId: tabId },
                pinnedHeaderRowsCount: 1,
            });
        }
    }
    return updates;
}
