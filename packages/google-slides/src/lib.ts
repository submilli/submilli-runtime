// Synchronous, strongly-typed Google Slides API v1 client:
// - Normalized presentation, page, shape, table, image, and speaker notes types
// - Reads: `getPresentation`, `getPage`, `getThumbnail`, `extractText`
// - Writes: `createPresentation`, `replaceAllText`, `updateSpeakerNotes`,
//   `duplicateSlide`, `deleteSlide`, and typed `batchUpdate` (with automatic
//   field masks and `imageHosts` / `requestTypes` policy fields)
// - Pure in-memory helpers: `extractPresentationText`, `toMarkdown`, `getSlide`,
//   `getSpeakerNotes`, `findText`

import { get, post, Response } from "submilli:http";
import { encodeComponent, encodeQuery } from "submilli:url";
import secrets from "submilli:secrets";
import { check } from "submilli:security";
import { decodeGoogleError, SlidesError, validationError } from "./errors";
import { extractPresentationText, getSpeakerNotes } from "./helpers";
import { parseBatchUpdateResult, parsePage, parsePresentation, parseThumbnail } from "./parse";
import {
    encodeCreatePresentationPayload,
    encodeDuplicateObjectRequest,
    encodeReplaceAllTextRules,
    encodeUpdateList,
    normalizePresentationId,
    requireObjectId,
    validateThumbnailOptions,
} from "./request";
import {
    BatchUpdateOptions,
    BatchUpdateResult,
    CreatePresentationOptions,
    DeleteSlideOptions,
    DeleteSlideResult,
    DuplicateSlideOptions,
    DuplicateSlideResult,
    ExtractedPresentationText,
    GetThumbnailOptions,
    Link,
    ObjectIdMapping,
    Page,
    Presentation,
    ReplaceAllTextOptions,
    ReplaceAllTextResult,
    SlideUpdate,
    TextReplacement,
    Thumbnail,
    UpdateSpeakerNotesOptions,
    UpdateSpeakerNotesResult,
} from "./types";

export { SlidesError } from "./errors";
export { extractPresentationText, findText, getSlide, getSpeakerNotes, toMarkdown } from "./helpers";
export type {
    AffineTransform,
    BaselineOffset,
    BatchUpdateOptions,
    BatchUpdateResult,
    BulletGlyphPreset,
    ColorHex,
    CreateImageUpdate,
    CreateParagraphBulletsUpdate,
    CreatePresentationOptions,
    CreateShapeUpdate,
    CreateSlideUpdate,
    CreateTableUpdate,
    DeleteObjectUpdate,
    DeleteParagraphBulletsUpdate,
    DeleteSlideOptions,
    DeleteSlideResult,
    DeleteTableColumnUpdate,
    DeleteTableRowUpdate,
    DeleteTextUpdate,
    DuplicateObjectUpdate,
    DuplicateSlideOptions,
    DuplicateSlideResult,
    ElementTransformInput,
    ExtractedPresentationText,
    ExtractedSlideText,
    FindTextOptions,
    GetThumbnailOptions,
    Image,
    ImageReplaceMethod,
    InsertTableColumnsUpdate,
    InsertTableRowsUpdate,
    InsertTextUpdate,
    LayoutProperties,
    Line,
    Link,
    MasterProperties,
    NotesProperties,
    ObjectIdMapping,
    Page,
    PageElement,
    PageElementContent,
    PageType,
    Placeholder,
    PredefinedLayout,
    Presentation,
    ReplaceAllShapesWithImageUpdate,
    ReplaceAllTextOptions,
    ReplaceAllTextResult,
    ReplaceAllTextUpdate,
    ReplaceImageUpdate,
    Shape,
    SheetsChart,
    SizePt,
    SlideProperties,
    SlideTextMatch,
    SlideUpdate,
    SpeakerNotes,
    SpeakerSpotlight,
    Table,
    TableCell,
    TableCellLocationInput,
    TableRow,
    TextContent,
    TextElement,
    TextElementContent,
    TextRangeInput,
    TextReplacement,
    TextStyle,
    TextStylePatch,
    Thumbnail,
    ThumbnailMimeType,
    ThumbnailSize,
    UpdatePageElementAltTextUpdate,
    UpdateReply,
    UpdateSlidePropertiesUpdate,
    UpdateSpeakerNotesOptions,
    UpdateSpeakerNotesResult,
    UpdateSlidesPositionUpdate,
    UpdateTextStyleUpdate,
    Video,
} from "./types";

const API = "https://slides.googleapis.com/v1/";

/**
 * Fetch a Google Slides presentation with normalized metadata, slides, shapes, tables,
 * and speaker notes object IDs, returning `null` when absent.
 * Accepts either a raw presentation ID (same as Drive `file.id`) or a
 * `docs.google.com/presentation/d/<id>/...` URL.
 * @param presentationRef Presentation ID or Google Slides URL.
 * @returns The parsed `Presentation`, or `null` when the presentation does not exist (HTTP 404).
 * @capability submilli/google-slides.getPresentation { presentationId: string }
 */
export function getPresentation(presentationRef: string): Presentation | null {
    const presentationId = normalizePresentationId(presentationRef);
    check("submilli/google-slides.getPresentation", { presentationId: presentationId });
    return fetchPresentation(presentationId);
}

/**
 * Fetch a single slide, master, or layout page by its `pageObjectId`, returning `null` when absent.
 * @param presentationRef Presentation ID or Google Slides URL.
 * @param pageObjectId Object ID of the page to fetch (e.g. a slide's `objectId`).
 * @returns The parsed `Page`, or `null` when the presentation or page does not exist (HTTP 404).
 * @capability submilli/google-slides.getPage { presentationId: string, pageObjectId: string }
 */
export function getPage(presentationRef: string, pageObjectId: string): Page | null {
    const presentationId = normalizePresentationId(presentationRef);
    const cleanPageId = requireObjectId(pageObjectId, "pageObjectId");
    check("submilli/google-slides.getPage", {
        presentationId: presentationId,
        pageObjectId: cleanPageId,
    });
    return fetchPage(presentationId, cleanPageId);
}

/**
 * Fetch a rendered thumbnail URL and dimensions for a single slide or page, returning `null` when absent.
 * @param presentationRef Presentation ID or Google Slides URL.
 * @param pageObjectId Object ID of the slide or page to render.
 * @param options Optional `mimeType` (`"PNG"`) and `thumbnailSize` (`"SMALL"`, `"MEDIUM"`, `"LARGE"`).
 * @returns The `Thumbnail` with `contentUrl`, `width`, and `height`, or `null` on HTTP 404.
 * @capability submilli/google-slides.getThumbnail { presentationId: string, pageObjectId: string }
 */
export function getThumbnail(
    presentationRef: string,
    pageObjectId: string,
    options: GetThumbnailOptions = {},
): Thumbnail | null {
    const presentationId = normalizePresentationId(presentationRef);
    const cleanPageId = requireObjectId(pageObjectId, "pageObjectId");
    const validated = validateThumbnailOptions(options);
    check("submilli/google-slides.getThumbnail", {
        presentationId: presentationId,
        pageObjectId: cleanPageId,
    });
    const query = new Map<string, string>();
    if (validated.mimeType !== undefined) {
        query.set("thumbnailProperties.mimeType", validated.mimeType);
    }
    if (validated.thumbnailSize !== undefined) {
        query.set("thumbnailProperties.thumbnailSize", validated.thumbnailSize);
    }
    const response = slidesRawGet(
        "presentations/" + encodeComponent(presentationId) + "/pages/" + encodeComponent(cleanPageId) + "/thumbnail",
        query,
    );
    if (response.status === 404) return null;
    return parseThumbnail(parseJson(requireOk(response)));
}

/**
 * Fetch a presentation and extract structured per-slide text, tables, and speaker notes,
 * returning `null` when absent.
 * @param presentationRef Presentation ID or Google Slides URL.
 * @returns Structured `ExtractedPresentationText`, or `null` when the presentation does not exist (HTTP 404).
 * @capability submilli/google-slides.extractText { presentationId: string }
 */
export function extractText(presentationRef: string): ExtractedPresentationText | null {
    const presentationId = normalizePresentationId(presentationRef);
    check("submilli/google-slides.extractText", { presentationId: presentationId });
    const presentation = fetchPresentation(presentationId);
    if (presentation === null) return null;
    return extractPresentationText(presentation);
}

/**
 * Create a new blank Google Slides presentation.
 * @param title Presentation title.
 * @param options Optional `pageSize` (in points) and `locale`.
 * @returns The created `Presentation` with its `presentationId`, `revisionId`, and initial slides.
 * @capability submilli/google-slides.createPresentation {}
 */
export function createPresentation(title: string, options: CreatePresentationOptions = {}): Presentation {
    const payload = encodeCreatePresentationPayload(title, options);
    check("submilli/google-slides.createPresentation", {});
    return parsePresentation(parseJson(slidesPost("presentations", payload)));
}

/**
 * Replace one or more text patterns across a presentation (or selected slides) in a single atomic batch.
 * Ideal for filling template placeholders such as `{{customer}}` and `{{metric}}`.
 * @param presentationRef Presentation ID or Google Slides URL.
 * @param replacements Non-empty array of `{ find, replace, matchCase?, pageObjectIds? }` rules.
 * @param options Optional default `pageObjectIds` and `requiredRevisionId`.
 * @returns Updated `revisionId`, total replacements made, and per-rule counts.
 * @capability submilli/google-slides.replaceAllText { presentationId: string, replacementCount: number }
 */
export function replaceAllText(
    presentationRef: string,
    replacements: TextReplacement[],
    options: ReplaceAllTextOptions = {},
): ReplaceAllTextResult {
    const presentationId = normalizePresentationId(presentationRef);
    // Snapshot caller-supplied arrays/objects into fresh locals before validation and `check()`.
    const copiedRules: TextReplacement[] = [];
    for (const rule of replacements) {
        const { find, replace, matchCase, pageObjectIds } = rule;
        let copiedRulePages: string[] | undefined;
        if (pageObjectIds !== undefined) {
            copiedRulePages = [];
            for (const id of pageObjectIds) copiedRulePages.push(id);
        }
        copiedRules.push({
            find: find,
            replace: replace,
            matchCase: matchCase,
            pageObjectIds: copiedRulePages,
        });
    }
    const { pageObjectIds: rawDefaultPages, requiredRevisionId: rawRevisionId } = options;
    let defaultPages: string[] | undefined;
    if (rawDefaultPages !== undefined) {
        defaultPages = [];
        for (const id of rawDefaultPages) defaultPages.push(id);
    }
    const requests = encodeReplaceAllTextRules(copiedRules, defaultPages);
    const requiredRevisionId = validateOptionalRevisionId(rawRevisionId);
    check("submilli/google-slides.replaceAllText", {
        presentationId: presentationId,
        replacementCount: requests.length,
    });
    const res = postBatchUpdate(presentationId, requests, requiredRevisionId);
    const occurrencesByRule: number[] = [];
    let total = 0;
    for (const reply of res.replies) {
        const count = reply.kind === "replaceAllText" ? reply.occurrencesChanged : 0;
        occurrencesByRule.push(count);
        total += count;
    }
    return {
        presentationId: res.presentationId || presentationId,
        revisionId: res.revisionId,
        totalOccurrencesChanged: total,
        occurrencesByRule: occurrencesByRule,
    };
}

/**
 * Replace the speaker notes text on a specific slide.
 * Reads the slide's notes page to locate its `speakerNotesObjectId` and clears existing notes
 * only when non-empty before inserting the new text.
 * @param presentationRef Presentation ID or Google Slides URL.
 * @param slideObjectId Object ID of the target slide.
 * @param text New speaker notes text (pass `""` to clear existing notes).
 * @param options Optional `requiredRevisionId` for optimistic concurrency control.
 * @returns Updated `speakerNotesObjectId` and `revisionId`.
 * @capability submilli/google-slides.updateSpeakerNotes { presentationId: string, slideObjectId: string }
 */
export function updateSpeakerNotes(
    presentationRef: string,
    slideObjectId: string,
    text: string,
    options: UpdateSpeakerNotesOptions = {},
): UpdateSpeakerNotesResult {
    const presentationId = normalizePresentationId(presentationRef);
    const cleanSlideId = requireObjectId(slideObjectId, "slideObjectId");
    const requiredRevisionId = validateOptionalRevisionId(options.requiredRevisionId);
    check("submilli/google-slides.updateSpeakerNotes", {
        presentationId: presentationId,
        slideObjectId: cleanSlideId,
    });

    const slide = requireSlidePage(presentationId, cleanSlideId);
    const existing = getSpeakerNotes(slide);
    const notesId = existing.speakerNotesObjectId;
    if (notesId === undefined || notesId.length === 0) {
        throw new SlidesError(
            "speaker_notes_not_found",
            "Slide " + cleanSlideId + " does not have a speakerNotesObjectId",
            0,
        );
    }

    const requests: Record<string, unknown>[] = [];
    // Google Slides rejects `deleteText` on an already empty shape, so only delete when non-empty.
    if (existing.text.length > 0) {
        requests.push({
            deleteText: {
                objectId: notesId,
                textRange: { type: "ALL" },
            },
        });
    }
    if (text.length > 0) {
        requests.push({
            insertText: {
                objectId: notesId,
                insertionIndex: 0,
                text: text,
            },
        });
    }
    if (requests.length === 0) {
        if (requiredRevisionId !== undefined) {
            const presentation = fetchPresentation(presentationId);
            if (presentation === null) {
                throw new SlidesError("not_found", "Presentation not found: " + presentationId, 404);
            }
            if (presentation.revisionId !== requiredRevisionId) {
                throw new SlidesError(
                    "FAILED_PRECONDITION",
                    "Presentation revision " + presentation.revisionId + " does not match requiredRevisionId " + requiredRevisionId,
                    412,
                );
            }
            return {
                presentationId: presentationId,
                slideObjectId: cleanSlideId,
                speakerNotesObjectId: notesId,
                revisionId: presentation.revisionId,
            };
        }
        return {
            presentationId: presentationId,
            slideObjectId: cleanSlideId,
            speakerNotesObjectId: notesId,
            revisionId: slide.revisionId ?? "",
        };
    }

    const res = postBatchUpdate(presentationId, requests, requiredRevisionId);
    return {
        presentationId: res.presentationId || presentationId,
        slideObjectId: cleanSlideId,
        speakerNotesObjectId: notesId,
        revisionId: res.revisionId,
    };
}

/**
 * Duplicate an existing slide in a presentation.
 * @param presentationRef Presentation ID or Google Slides URL.
 * @param slideObjectId Object ID of the slide to duplicate.
 * @param options Optional `objectIds` mapping for duplicated child elements and `requiredRevisionId`.
 * @returns The newly created slide's `newSlideObjectId` and updated `revisionId`.
 * @capability submilli/google-slides.duplicateSlide { presentationId: string, slideObjectId: string }
 */
export function duplicateSlide(
    presentationRef: string,
    slideObjectId: string,
    options: DuplicateSlideOptions = {},
): DuplicateSlideResult {
    const presentationId = normalizePresentationId(presentationRef);
    const cleanSlideId = requireObjectId(slideObjectId, "slideObjectId");
    const request = encodeDuplicateObjectRequest(cleanSlideId, options.objectIds, "slideObjectId");
    const requiredRevisionId = validateOptionalRevisionId(options.requiredRevisionId);
    check("submilli/google-slides.duplicateSlide", {
        presentationId: presentationId,
        slideObjectId: cleanSlideId,
    });
    requireSlidePage(presentationId, cleanSlideId);
    const res = postBatchUpdate(presentationId, [request], requiredRevisionId);
    const first = res.replies.length > 0 ? res.replies[0] : undefined;
    if (first === undefined || first.kind !== "duplicateObject" || first.objectId.length === 0) {
        throw new SlidesError("invalid_response", "Google Slides did not return the duplicated slide objectId", 0);
    }
    return {
        presentationId: res.presentationId || presentationId,
        sourceSlideObjectId: cleanSlideId,
        newSlideObjectId: first.objectId,
        revisionId: res.revisionId,
    };
}

/**
 * Delete a slide from a presentation.
 * @param presentationRef Presentation ID or Google Slides URL.
 * @param slideObjectId Object ID of the slide to delete.
 * @param options Optional `requiredRevisionId` for optimistic concurrency control.
 * @returns The deleted slide ID and updated `revisionId`.
 * @capability submilli/google-slides.deleteSlide { presentationId: string, slideObjectId: string }
 */
export function deleteSlide(
    presentationRef: string,
    slideObjectId: string,
    options: DeleteSlideOptions = {},
): DeleteSlideResult {
    const presentationId = normalizePresentationId(presentationRef);
    const cleanSlideId = requireObjectId(slideObjectId, "slideObjectId");
    const requiredRevisionId = validateOptionalRevisionId(options.requiredRevisionId);
    check("submilli/google-slides.deleteSlide", {
        presentationId: presentationId,
        slideObjectId: cleanSlideId,
    });
    requireSlidePage(presentationId, cleanSlideId);
    const res = postBatchUpdate(presentationId, [{ deleteObject: { objectId: cleanSlideId } }], requiredRevisionId);
    return {
        presentationId: res.presentationId || presentationId,
        deletedSlideObjectId: cleanSlideId,
        revisionId: res.revisionId,
    };
}

/**
 * Apply an atomic batch of strongly-typed `SlideUpdate` mutations to a presentation.
 * Style patches automatically compute Google's `fields` mask; pass `null` on a clearable property to reset it.
 * Image requests (`createImage`, `replaceImage`, `replaceAllShapesWithImage`) surface their normalized
 * target hosts in `imageHosts` for Blueprint filtering.
 * @param presentationRef Presentation ID or Google Slides URL.
 * @param updates Non-empty array of typed `SlideUpdate` mutations.
 * @param options Optional `requiredRevisionId` for optimistic concurrency control.
 * @returns The updated `revisionId` and one typed `UpdateReply` per request sent.
 * @capability submilli/google-slides.batchUpdate { presentationId: string, requestTypes: string[], requestCount: number, imageHosts: string[] }
 */
export function batchUpdate(
    presentationRef: string,
    updates: SlideUpdate[],
    options: BatchUpdateOptions = {},
): BatchUpdateResult {
    const presentationId = normalizePresentationId(presentationRef);
    const { requiredRevisionId: rawRevisionId } = options;
    const requiredRevisionId = validateOptionalRevisionId(rawRevisionId);
    // Read each caller-supplied property once into fresh locals before encoding and `check()`.
    // Snapshotting stays inline and shared properties are hoisted before `switch (u.kind)` to satisfy
    // Submilli's intra-procedural, flow-insensitive `check_discipline` single-read analysis.
    const snapped: SlideUpdate[] = [];
    for (const u of updates) {
        const objectId = "objectId" in u ? u.objectId : undefined;
        const pageObjectId = "pageObjectId" in u ? u.pageObjectId : undefined;
        const tableObjectId = "tableObjectId" in u ? u.tableObjectId : undefined;
        const insertionIndex = "insertionIndex" in u ? u.insertionIndex : undefined;
        const rawCell = "cellLocation" in u ? u.cellLocation : undefined;
        const cell = rawCell !== undefined
            ? { rowIndex: rawCell.rowIndex, columnIndex: rawCell.columnIndex }
            : undefined;
        const rawRange = "textRange" in u ? u.textRange : undefined;
        const range = rawRange !== undefined
            ? { type: rawRange.type, startIndex: rawRange.startIndex, endIndex: rawRange.endIndex }
            : undefined;
        const rawSize = "size" in u ? u.size : undefined;
        const size = rawSize !== undefined
            ? { widthPt: rawSize.widthPt, heightPt: rawSize.heightPt }
            : undefined;
        const rawTransform = "transform" in u ? u.transform : undefined;
        const transform = rawTransform !== undefined
            ? { xPt: rawTransform.xPt, yPt: rawTransform.yPt, scaleX: rawTransform.scaleX, scaleY: rawTransform.scaleY }
            : undefined;
        const matchCase = "matchCase" in u ? u.matchCase : undefined;
        const rawPageIds = "pageObjectIds" in u ? u.pageObjectIds : undefined;
        let pageObjectIds: string[] | undefined;
        if (rawPageIds !== undefined) {
            pageObjectIds = [];
            for (const p of rawPageIds) pageObjectIds.push(p);
        }
        const url = "url" in u ? u.url : undefined;
        const imageReplaceMethod = "imageReplaceMethod" in u ? u.imageReplaceMethod : undefined;
        const count = "number" in u ? u.number : undefined;
        switch (u.kind) {
            case "replaceAllText": {
                const { find, replace } = u;
                snapped.push({ kind: "replaceAllText", find: find, replace: replace, matchCase: matchCase, pageObjectIds: pageObjectIds });
                break;
            }
            case "insertText": {
                const { text } = u;
                snapped.push({ kind: "insertText", objectId: objectId ?? "", text: text, insertionIndex: insertionIndex, cellLocation: cell });
                break;
            }
            case "deleteText": {
                snapped.push({ kind: "deleteText", objectId: objectId ?? "", textRange: range ?? { type: "ALL" }, cellLocation: cell });
                break;
            }
            case "updateTextStyle": {
                const { style } = u;
                const sLink = style.link;
                let copiedLink: Link | null | undefined;
                if (sLink === undefined || sLink === null) {
                    copiedLink = sLink;
                } else {
                    switch (sLink.kind) {
                        case "url":
                            copiedLink = { kind: "url", url: sLink.url };
                            break;
                        case "relativeSlide":
                            copiedLink = { kind: "relativeSlide", relativeLink: sLink.relativeLink };
                            break;
                        case "pageObjectId":
                            copiedLink = { kind: "pageObjectId", pageObjectId: sLink.pageObjectId };
                            break;
                        case "slideIndex":
                            copiedLink = { kind: "slideIndex", slideIndex: sLink.slideIndex };
                            break;
                    }
                }
                snapped.push({
                    kind: "updateTextStyle",
                    objectId: objectId ?? "",
                    style: {
                        bold: style.bold,
                        italic: style.italic,
                        underline: style.underline,
                        strikethrough: style.strikethrough,
                        smallCaps: style.smallCaps,
                        fontFamily: style.fontFamily,
                        fontSizePt: style.fontSizePt,
                        foregroundColor: style.foregroundColor,
                        backgroundColor: style.backgroundColor,
                        baselineOffset: style.baselineOffset,
                        link: copiedLink,
                    },
                    textRange: range,
                    cellLocation: cell,
                });
                break;
            }
            case "createParagraphBullets": {
                const { bulletPreset } = u;
                snapped.push({ kind: "createParagraphBullets", objectId: objectId ?? "", bulletPreset: bulletPreset, textRange: range, cellLocation: cell });
                break;
            }
            case "deleteParagraphBullets": {
                snapped.push({ kind: "deleteParagraphBullets", objectId: objectId ?? "", textRange: range, cellLocation: cell });
                break;
            }
            case "createSlide": {
                const { predefinedLayout, layoutId } = u;
                snapped.push({ kind: "createSlide", objectId: objectId, insertionIndex: insertionIndex, predefinedLayout: predefinedLayout, layoutId: layoutId });
                break;
            }
            case "duplicateObject": {
                const { objectIds } = u;
                let copiedIds: ObjectIdMapping[] | undefined;
                if (objectIds !== undefined) {
                    copiedIds = [];
                    for (const entry of objectIds) {
                        const { sourceObjectId, copyObjectId } = entry;
                        copiedIds.push({ sourceObjectId: sourceObjectId, copyObjectId: copyObjectId });
                    }
                }
                snapped.push({ kind: "duplicateObject", objectId: objectId ?? "", objectIds: copiedIds });
                break;
            }
            case "deleteObject": {
                snapped.push({ kind: "deleteObject", objectId: objectId ?? "" });
                break;
            }
            case "updateSlidesPosition": {
                const { slideObjectIds } = u;
                const ids: string[] = [];
                for (const id of slideObjectIds) ids.push(id);
                snapped.push({ kind: "updateSlidesPosition", slideObjectIds: ids, insertionIndex: insertionIndex ?? 0 });
                break;
            }
            case "createShape": {
                const { shapeType } = u;
                snapped.push({ kind: "createShape", objectId: objectId, shapeType: shapeType, pageObjectId: pageObjectId ?? "", size: size, transform: transform });
                break;
            }
            case "createImage": {
                snapped.push({ kind: "createImage", objectId: objectId, url: url ?? "", pageObjectId: pageObjectId ?? "", size: size, transform: transform });
                break;
            }
            case "replaceAllShapesWithImage": {
                const { imageUrl, containsText } = u;
                snapped.push({
                    kind: "replaceAllShapesWithImage",
                    imageUrl: imageUrl,
                    containsText: containsText,
                    matchCase: matchCase,
                    imageReplaceMethod: imageReplaceMethod,
                    pageObjectIds: pageObjectIds,
                });
                break;
            }
            case "replaceImage": {
                const { imageObjectId } = u;
                snapped.push({ kind: "replaceImage", imageObjectId: imageObjectId, url: url ?? "", imageReplaceMethod: imageReplaceMethod });
                break;
            }
            case "createTable": {
                const { rows, columns } = u;
                snapped.push({ kind: "createTable", objectId: objectId, pageObjectId: pageObjectId ?? "", rows: rows, columns: columns, size: size, transform: transform });
                break;
            }
            case "insertTableRows": {
                const { insertBelow } = u;
                snapped.push({
                    kind: "insertTableRows",
                    tableObjectId: tableObjectId ?? "",
                    cellLocation: cell ?? { rowIndex: 0, columnIndex: 0 },
                    insertBelow: insertBelow,
                    number: count,
                });
                break;
            }
            case "insertTableColumns": {
                const { insertRight } = u;
                snapped.push({
                    kind: "insertTableColumns",
                    tableObjectId: tableObjectId ?? "",
                    cellLocation: cell ?? { rowIndex: 0, columnIndex: 0 },
                    insertRight: insertRight,
                    number: count,
                });
                break;
            }
            case "deleteTableRow": {
                snapped.push({
                    kind: "deleteTableRow",
                    tableObjectId: tableObjectId ?? "",
                    cellLocation: cell ?? { rowIndex: 0, columnIndex: 0 },
                });
                break;
            }
            case "deleteTableColumn": {
                snapped.push({
                    kind: "deleteTableColumn",
                    tableObjectId: tableObjectId ?? "",
                    cellLocation: cell ?? { rowIndex: 0, columnIndex: 0 },
                });
                break;
            }
            case "updatePageElementAltText": {
                const { title, description } = u;
                snapped.push({ kind: "updatePageElementAltText", objectId: objectId ?? "", title: title, description: description });
                break;
            }
            case "updateSlideProperties": {
                const { isSkipped } = u;
                snapped.push({ kind: "updateSlideProperties", objectId: objectId ?? "", isSkipped: isSkipped });
                break;
            }
        }
    }
    const encoded = encodeUpdateList(snapped);
    check("submilli/google-slides.batchUpdate", {
        presentationId: presentationId,
        requestTypes: encoded.requestTypes,
        requestCount: encoded.requests.length,
        imageHosts: encoded.imageHosts,
    });
    return postBatchUpdate(presentationId, encoded.requests, requiredRevisionId);
}

// ---------------------------------------------------------------------------
// Internal HTTP & batch helpers
// ---------------------------------------------------------------------------

function requireSlidePage(presentationId: string, slideObjectId: string): Page {
    const page = fetchPage(presentationId, slideObjectId);
    if (page === null) {
        throw new SlidesError("not_found", "Slide not found: " + slideObjectId, 404);
    }
    if (page.pageType !== "SLIDE") {
        throw new SlidesError(
            "not_a_slide",
            "Object " + slideObjectId + " is a " + page.pageType + ", not a SLIDE",
            0,
        );
    }
    return page;
}

function fetchPresentation(presentationId: string): Presentation | null {
    const response = slidesRawGet("presentations/" + encodeComponent(presentationId), new Map<string, string>());
    if (response.status === 404) return null;
    return parsePresentation(parseJson(requireOk(response)));
}

function fetchPage(presentationId: string, pageObjectId: string): Page | null {
    const response = slidesRawGet(
        "presentations/" + encodeComponent(presentationId) + "/pages/" + encodeComponent(pageObjectId),
        new Map<string, string>(),
    );
    if (response.status === 404) return null;
    return parsePage(parseJson(requireOk(response)));
}

function postBatchUpdate(
    presentationId: string,
    requests: Record<string, unknown>[],
    requiredRevisionId: string | undefined,
): BatchUpdateResult {
    const payload: Record<string, unknown> = { requests: requests };
    if (requiredRevisionId !== undefined) {
        payload["writeControl"] = { requiredRevisionId: requiredRevisionId };
    }
    const response = slidesPost("presentations/" + encodeComponent(presentationId) + ":batchUpdate", payload);
    return parseBatchUpdateResult(parseJson(response));
}

function validateOptionalRevisionId(revisionId: string | undefined): string | undefined {
    if (revisionId === undefined) return undefined;
    const trimmed = revisionId.trim();
    if (trimmed.length === 0) {
        throw validationError("invalid_input", "requiredRevisionId cannot be empty");
    }
    return trimmed;
}

function slidesRawGet(path: string, query: Map<string, string>): Response {
    const encoded = encodeQuery(query);
    return get(API + path + (encoded.length > 0 ? "?" + encoded : ""), authHeaders());
}

function slidesPost(path: string, payload: Record<string, unknown>): Response {
    return requireOk(post(API + path, payload, authHeaders()));
}

function authHeaders(): Map<string, string> {
    const token = secrets.get("GOOGLE_ACCESS_TOKEN");
    if (token === undefined) {
        throw new SlidesError("missing_token", "GOOGLE_ACCESS_TOKEN is not bound", 0);
    }
    const headers = new Map<string, string>();
    headers.set("Authorization", "Bearer " + token);
    headers.set("Accept", "application/json");
    return headers;
}

function requireOk(response: Response): Response {
    if (response.ok) return response;
    throw decodeGoogleError(response);
}

function parseJson(response: Response): Record<string, unknown> {
    if (response.body.trim().length === 0) {
        throw new SlidesError("invalid_response", "Google Slides returned an empty response body", response.status);
    }
    let parsed: unknown;
    try {
        parsed = JSON.parse(response.body);
    } catch (_err) {
        throw new SlidesError("invalid_response", "Google Slides returned non-JSON body", response.status);
    }
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
        throw new SlidesError("invalid_response", "Google Slides returned a non-object JSON response", response.status);
    }
    return parsed as Record<string, unknown>;
}
