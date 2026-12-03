import { parse } from "submilli:url";
import { validationError } from "./errors";
import {
    ColorHex,
    CreatePresentationOptions,
    ElementTransformInput,
    GetThumbnailOptions,
    Link,
    ObjectIdMapping,
    SizePt,
    SlideUpdate,
    TableCellLocationInput,
    TextRangeInput,
    TextReplacement,
    TextStylePatch,
    ThumbnailMimeType,
    ThumbnailSize,
} from "./types";

const PRESENTATION_ID_PATTERN = /^[A-Za-z0-9_-]{1,256}$/;
const OBJECT_ID_PATTERN = /^[A-Za-z0-9_.:-]{1,256}$/;
const DIGITS_PATTERN = /^[0-9]+$/;
const HEX_SHORT = /^#[0-9A-Fa-f]{3}$/;
const HEX_LONG = /^#[0-9A-Fa-f]{6}$/;

const VALID_THUMBNAIL_MIME_TYPES: ThumbnailMimeType[] = ["PNG"];
const VALID_THUMBNAIL_SIZES: ThumbnailSize[] = [
    "THUMBNAIL_SIZE_UNSPECIFIED",
    "LARGE",
    "MEDIUM",
    "SMALL",
    "WIDTH2000_PX",
];
const VALID_TEXT_RANGE_TYPES = ["FIXED_RANGE", "FROM_START_INDEX", "ALL"];
const VALID_IMAGE_REPLACE_METHODS = ["CENTER_INSIDE", "CENTER_CROP"];
const VALID_BASELINE_OFFSETS = ["BASELINE_OFFSET_UNSPECIFIED", "NONE", "SUPERSCRIPT", "SUBSCRIPT"];

interface EncodedPatch {
    body: Record<string, unknown>;
    fields: string[];
}

// ---------------------------------------------------------------------------
// Public normalization & top-level encoders (helpers below callers)
// ---------------------------------------------------------------------------

// Normalize either a raw Google Slides presentation ID or a
// `https://docs.google.com/presentation/d/<id>/...` URL into the canonical presentation ID.
export function normalizePresentationId(presentationRef: string): string {
    const trimmed = presentationRef.trim();
    if (trimmed.length === 0) {
        throw validationError("invalid_presentation_id", "presentationId cannot be empty");
    }
    if (trimmed.includes("://")) {
        const parsed = parseUrlOrThrow(
            trimmed,
            "invalid_presentation_id",
            "Malformed Google Slides URL: " + JSON.stringify(presentationRef),
        );
        if (parsed.protocol.toLowerCase() !== "https" || parsed.host.toLowerCase() !== "docs.google.com" || parsed.port !== undefined) {
            throw validationError(
                "invalid_presentation_id",
                "Expected an https://docs.google.com/presentation/d/<id> URL, got " + JSON.stringify(presentationRef),
            );
        }
        const extracted = extractSlidesPathId(parsed.path);
        if (extracted === null) {
            throw validationError(
                "invalid_presentation_id",
                "Could not extract a valid Google Slides presentation ID from URL " + JSON.stringify(presentationRef),
            );
        }
        return extracted;
    }
    if (!PRESENTATION_ID_PATTERN.test(trimmed)) {
        throw validationError("invalid_presentation_id", "Invalid Google Slides presentation ID: " + JSON.stringify(presentationRef));
    }
    return trimmed;
}

export function requireObjectId(objectId: string, label: string = "objectId"): string {
    const trimmed = objectId.trim();
    if (trimmed.length === 0 || trimmed === "." || trimmed.includes("..") || !OBJECT_ID_PATTERN.test(trimmed)) {
        throw validationError("invalid_object_id", "Invalid " + label + ": " + JSON.stringify(objectId));
    }
    return trimmed;
}

export function validateThumbnailOptions(options: GetThumbnailOptions): { mimeType?: ThumbnailMimeType; thumbnailSize?: ThumbnailSize } {
    const mimeType = options.mimeType;
    if (mimeType !== undefined && !VALID_THUMBNAIL_MIME_TYPES.includes(mimeType)) {
        throw validationError("invalid_input", "Unsupported thumbnail mimeType: " + JSON.stringify(mimeType));
    }
    const thumbnailSize = options.thumbnailSize;
    if (thumbnailSize !== undefined && !VALID_THUMBNAIL_SIZES.includes(thumbnailSize)) {
        throw validationError("invalid_input", "Unsupported thumbnailSize: " + JSON.stringify(thumbnailSize));
    }
    return { mimeType: mimeType, thumbnailSize: thumbnailSize };
}

export function encodeCreatePresentationPayload(title: string, options: CreatePresentationOptions): Record<string, unknown> {
    const cleanTitle = title.trim();
    if (cleanTitle.length === 0) {
        throw validationError("invalid_input", "title cannot be empty");
    }
    const { pageSize, locale } = options;
    const payload: Record<string, unknown> = { title: cleanTitle };
    if (pageSize !== undefined) {
        const { widthPt, heightPt } = pageSize;
        const snappedSize: SizePt = { widthPt: widthPt, heightPt: heightPt };
        requireBothDimensions(snappedSize, "pageSize");
        payload["pageSize"] = encodeSizePt(snappedSize, "pageSize");
    }
    if (locale !== undefined) {
        payload["locale"] = requireNonEmpty(locale, "locale");
    }
    return payload;
}

export function encodeReplaceAllTextRules(
    replacements: TextReplacement[],
    defaultPageObjectIds: string[] | undefined,
): Record<string, unknown>[] {
    if (replacements.length === 0) {
        throw validationError("empty_updates", "replacements cannot be empty");
    }
    const validatedDefaults = defaultPageObjectIds !== undefined
        ? validateObjectIdList(defaultPageObjectIds, "pageObjectIds")
        : undefined;
    const requests: Record<string, unknown>[] = [];
    for (const rule of replacements) {
        const pageIds = rule.pageObjectIds !== undefined
            ? validateObjectIdList(rule.pageObjectIds, "pageObjectIds")
            : validatedDefaults;
        requests.push(encodeReplaceAllText(rule.find, rule.replace, rule.matchCase, pageIds));
    }
    return requests;
}

export function encodeDuplicateObjectRequest(
    objectId: string,
    objectIds: ObjectIdMapping[] | undefined,
    label: string = "objectId",
): Record<string, unknown> {
    const cleanId = requireObjectId(objectId, label);
    const body: Record<string, unknown> = { objectId: cleanId };
    if (objectIds !== undefined && objectIds.length > 0) {
        const mapped: Record<string, string> = {};
        for (const entry of objectIds) {
            const k = requireObjectId(entry.sourceObjectId, "objectIds.sourceObjectId");
            const v = requireObjectId(entry.copyObjectId, "objectIds.copyObjectId");
            mapped[k] = v;
        }
        body["objectIds"] = mapped;
    }
    return { duplicateObject: body };
}

export function encodeUpdateList(updates: SlideUpdate[]): {
    requests: Record<string, unknown>[];
    requestTypes: string[];
    imageHosts: string[];
} {
    if (updates.length === 0) {
        throw validationError("empty_updates", "updates cannot be empty");
    }
    const requests: Record<string, unknown>[] = [];
    const seenTypes = new Set<string>();
    const requestTypes: string[] = [];
    const seenHosts = new Set<string>();
    const imageHosts: string[] = [];
    for (const update of updates) {
        const encoded = encodeUpdate(update);
        requests.push(encoded.request);
        if (!seenTypes.has(encoded.requestType)) {
            seenTypes.add(encoded.requestType);
            requestTypes.push(encoded.requestType);
        }
        if (encoded.imageHost !== undefined && !seenHosts.has(encoded.imageHost)) {
            seenHosts.add(encoded.imageHost);
            imageHosts.push(encoded.imageHost);
        }
    }
    imageHosts.sort();
    return { requests: requests, requestTypes: requestTypes, imageHosts: imageHosts };
}

// ---------------------------------------------------------------------------
// SlideUpdate encoders
// ---------------------------------------------------------------------------

function encodeUpdate(update: SlideUpdate): {
    requestType: string;
    request: Record<string, unknown>;
    imageHost?: string;
} {
    switch (update.kind) {
        case "replaceAllText": {
            const pageIds = update.pageObjectIds !== undefined
                ? validateObjectIdList(update.pageObjectIds, "pageObjectIds")
                : undefined;
            return {
                requestType: "replaceAllText",
                request: encodeReplaceAllText(update.find, update.replace, update.matchCase, pageIds),
            };
        }
        case "insertText": {
            if (update.text.length === 0) {
                throw validationError("invalid_input", "insertText.text cannot be empty");
            }
            const body: Record<string, unknown> = {
                objectId: requireObjectId(update.objectId, "objectId"),
                text: update.text,
            };
            if (update.insertionIndex !== undefined) {
                body["insertionIndex"] = requireNonNegInt(update.insertionIndex, "insertionIndex");
            }
            if (update.cellLocation !== undefined) {
                body["cellLocation"] = encodeCellLocation(update.cellLocation);
            }
            return { requestType: "insertText", request: { insertText: body } };
        }
        case "deleteText": {
            const body: Record<string, unknown> = {
                objectId: requireObjectId(update.objectId, "objectId"),
                textRange: encodeTextRange(update.textRange),
            };
            if (update.cellLocation !== undefined) {
                body["cellLocation"] = encodeCellLocation(update.cellLocation);
            }
            return { requestType: "deleteText", request: { deleteText: body } };
        }
        case "updateTextStyle": {
            const patch = encodeTextStylePatch(update.style);
            if (patch.fields.length === 0) {
                throw validationError("empty_style_patch", "updateTextStyle.style must specify at least one property");
            }
            const body: Record<string, unknown> = {
                objectId: requireObjectId(update.objectId, "objectId"),
                style: patch.body,
                fields: patch.fields.join(","),
            };
            if (update.textRange !== undefined) {
                body["textRange"] = encodeTextRange(update.textRange);
            }
            if (update.cellLocation !== undefined) {
                body["cellLocation"] = encodeCellLocation(update.cellLocation);
            }
            return { requestType: "updateTextStyle", request: { updateTextStyle: body } };
        }
        case "createParagraphBullets": {
            const body: Record<string, unknown> = {
                objectId: requireObjectId(update.objectId, "objectId"),
            };
            if (update.bulletPreset !== undefined) {
                body["bulletPreset"] = requireNonEmpty(update.bulletPreset, "bulletPreset");
            }
            if (update.textRange !== undefined) {
                body["textRange"] = encodeTextRange(update.textRange);
            }
            if (update.cellLocation !== undefined) {
                body["cellLocation"] = encodeCellLocation(update.cellLocation);
            }
            return { requestType: "createParagraphBullets", request: { createParagraphBullets: body } };
        }
        case "deleteParagraphBullets": {
            const body: Record<string, unknown> = {
                objectId: requireObjectId(update.objectId, "objectId"),
            };
            if (update.textRange !== undefined) {
                body["textRange"] = encodeTextRange(update.textRange);
            }
            if (update.cellLocation !== undefined) {
                body["cellLocation"] = encodeCellLocation(update.cellLocation);
            }
            return { requestType: "deleteParagraphBullets", request: { deleteParagraphBullets: body } };
        }
        case "createSlide": {
            if (update.predefinedLayout !== undefined && update.layoutId !== undefined) {
                throw validationError("invalid_input", "Specify at most one of predefinedLayout or layoutId in createSlide");
            }
            const body: Record<string, unknown> = {};
            if (update.objectId !== undefined) {
                body["objectId"] = requireObjectId(update.objectId, "objectId");
            }
            if (update.insertionIndex !== undefined) {
                body["insertionIndex"] = requireNonNegInt(update.insertionIndex, "insertionIndex");
            }
            if (update.predefinedLayout !== undefined) {
                body["slideLayoutReference"] = { predefinedLayout: requireNonEmpty(update.predefinedLayout, "predefinedLayout") };
            } else if (update.layoutId !== undefined) {
                body["slideLayoutReference"] = { layoutId: requireObjectId(update.layoutId, "layoutId") };
            }
            return { requestType: "createSlide", request: { createSlide: body } };
        }
        case "duplicateObject": {
            return {
                requestType: "duplicateObject",
                request: encodeDuplicateObjectRequest(update.objectId, update.objectIds),
            };
        }
        case "deleteObject": {
            return {
                requestType: "deleteObject",
                request: { deleteObject: { objectId: requireObjectId(update.objectId, "objectId") } },
            };
        }
        case "updateSlidesPosition": {
            return {
                requestType: "updateSlidesPosition",
                request: {
                    updateSlidesPosition: {
                        slideObjectIds: validateObjectIdList(update.slideObjectIds, "slideObjectIds"),
                        insertionIndex: requireNonNegInt(update.insertionIndex, "insertionIndex"),
                    },
                },
            };
        }
        case "createShape": {
            if (update.size !== undefined) requireBothDimensions(update.size, "size");
            const body: Record<string, unknown> = {
                shapeType: requireNonEmpty(update.shapeType, "shapeType"),
                elementProperties: encodeElementProperties(update.pageObjectId, update.size, update.transform),
            };
            if (update.objectId !== undefined) {
                body["objectId"] = requireObjectId(update.objectId, "objectId");
            }
            return { requestType: "createShape", request: { createShape: body } };
        }
        case "createImage": {
            const validatedUrl = validateHttpUrl(update.url, "url");
            const body: Record<string, unknown> = {
                url: validatedUrl.url,
                elementProperties: encodeElementProperties(update.pageObjectId, update.size, update.transform),
            };
            if (update.objectId !== undefined) {
                body["objectId"] = requireObjectId(update.objectId, "objectId");
            }
            return { requestType: "createImage", request: { createImage: body }, imageHost: validatedUrl.host };
        }
        case "replaceAllShapesWithImage": {
            if (update.containsText.length === 0) {
                throw validationError("invalid_input", "containsText cannot be empty");
            }
            const validatedUrl = validateHttpUrl(update.imageUrl, "imageUrl");
            const body: Record<string, unknown> = {
                imageUrl: validatedUrl.url,
                containsText: {
                    text: update.containsText,
                    matchCase: update.matchCase !== false,
                },
            };
            if (update.imageReplaceMethod !== undefined) {
                if (!VALID_IMAGE_REPLACE_METHODS.includes(update.imageReplaceMethod)) {
                    throw validationError("invalid_input", "Invalid imageReplaceMethod: " + JSON.stringify(update.imageReplaceMethod));
                }
                body["imageReplaceMethod"] = update.imageReplaceMethod;
            }
            if (update.pageObjectIds !== undefined) {
                body["pageObjectIds"] = validateObjectIdList(update.pageObjectIds, "pageObjectIds");
            }
            return {
                requestType: "replaceAllShapesWithImage",
                request: { replaceAllShapesWithImage: body },
                imageHost: validatedUrl.host,
            };
        }
        case "replaceImage": {
            const validatedUrl = validateHttpUrl(update.url, "url");
            const body: Record<string, unknown> = {
                imageObjectId: requireObjectId(update.imageObjectId, "imageObjectId"),
                url: validatedUrl.url,
            };
            if (update.imageReplaceMethod !== undefined) {
                if (!VALID_IMAGE_REPLACE_METHODS.includes(update.imageReplaceMethod)) {
                    throw validationError("invalid_input", "Invalid imageReplaceMethod: " + JSON.stringify(update.imageReplaceMethod));
                }
                body["imageReplaceMethod"] = update.imageReplaceMethod;
            }
            return { requestType: "replaceImage", request: { replaceImage: body }, imageHost: validatedUrl.host };
        }
        case "createTable": {
            if (update.size !== undefined) requireBothDimensions(update.size, "size");
            const body: Record<string, unknown> = {
                rows: requirePosInt(update.rows, "rows"),
                columns: requirePosInt(update.columns, "columns"),
                elementProperties: encodeElementProperties(update.pageObjectId, update.size, update.transform),
            };
            if (update.objectId !== undefined) {
                body["objectId"] = requireObjectId(update.objectId, "objectId");
            }
            return { requestType: "createTable", request: { createTable: body } };
        }
        case "insertTableRows": {
            const body: Record<string, unknown> = {
                tableObjectId: requireObjectId(update.tableObjectId, "tableObjectId"),
                cellLocation: encodeCellLocation(update.cellLocation),
                insertBelow: update.insertBelow !== false,
                number: update.number !== undefined ? requirePosInt(update.number, "number") : 1,
            };
            return { requestType: "insertTableRows", request: { insertTableRows: body } };
        }
        case "insertTableColumns": {
            const body: Record<string, unknown> = {
                tableObjectId: requireObjectId(update.tableObjectId, "tableObjectId"),
                cellLocation: encodeCellLocation(update.cellLocation),
                insertRight: update.insertRight !== false,
                number: update.number !== undefined ? requirePosInt(update.number, "number") : 1,
            };
            return { requestType: "insertTableColumns", request: { insertTableColumns: body } };
        }
        case "deleteTableRow": {
            return {
                requestType: "deleteTableRow",
                request: {
                    deleteTableRow: {
                        tableObjectId: requireObjectId(update.tableObjectId, "tableObjectId"),
                        cellLocation: encodeCellLocation(update.cellLocation),
                    },
                },
            };
        }
        case "deleteTableColumn": {
            return {
                requestType: "deleteTableColumn",
                request: {
                    deleteTableColumn: {
                        tableObjectId: requireObjectId(update.tableObjectId, "tableObjectId"),
                        cellLocation: encodeCellLocation(update.cellLocation),
                    },
                },
            };
        }
        case "updatePageElementAltText": {
            if (update.title === undefined && update.description === undefined) {
                throw validationError("invalid_input", "updatePageElementAltText requires title or description");
            }
            const body: Record<string, unknown> = {
                objectId: requireObjectId(update.objectId, "objectId"),
            };
            if (update.title !== undefined) body["title"] = update.title;
            if (update.description !== undefined) body["description"] = update.description;
            return { requestType: "updatePageElementAltText", request: { updatePageElementAltText: body } };
        }
        case "updateSlideProperties": {
            return {
                requestType: "updateSlideProperties",
                request: {
                    updateSlideProperties: {
                        objectId: requireObjectId(update.objectId, "objectId"),
                        slideProperties: { isSkipped: update.isSkipped },
                        fields: "isSkipped",
                    },
                },
            };
        }
    }
}

function encodeReplaceAllText(
    find: string,
    replace: string,
    matchCase: boolean | undefined,
    pageObjectIds: string[] | undefined,
): Record<string, unknown> {
    if (find.length === 0) {
        throw validationError("invalid_input", "replaceAllText.find cannot be empty");
    }
    const body: Record<string, unknown> = {
        containsText: {
            text: find,
            matchCase: matchCase !== false,
        },
        replaceText: replace,
    };
    if (pageObjectIds !== undefined) {
        body["pageObjectIds"] = pageObjectIds;
    }
    return { replaceAllText: body };
}

function encodeTextStylePatch(style: TextStylePatch): EncodedPatch {
    const body: Record<string, unknown> = {};
    const fields: string[] = [];
    if (style.bold !== undefined) {
        fields.push("bold");
        if (style.bold !== null) body["bold"] = style.bold;
    }
    if (style.italic !== undefined) {
        fields.push("italic");
        if (style.italic !== null) body["italic"] = style.italic;
    }
    if (style.underline !== undefined) {
        fields.push("underline");
        if (style.underline !== null) body["underline"] = style.underline;
    }
    if (style.strikethrough !== undefined) {
        fields.push("strikethrough");
        if (style.strikethrough !== null) body["strikethrough"] = style.strikethrough;
    }
    if (style.smallCaps !== undefined) {
        fields.push("smallCaps");
        if (style.smallCaps !== null) body["smallCaps"] = style.smallCaps;
    }
    if (style.fontFamily !== undefined) {
        fields.push("fontFamily");
        if (style.fontFamily !== null) body["fontFamily"] = requireNonEmpty(style.fontFamily, "style.fontFamily");
    }
    if (style.fontSizePt !== undefined) {
        fields.push("fontSize");
        if (style.fontSizePt !== null) {
            const size = requireFinite(style.fontSizePt, "style.fontSizePt");
            if (size <= 0) {
                throw validationError("invalid_input", "style.fontSizePt must be positive");
            }
            body["fontSize"] = { magnitude: size, unit: "PT" };
        }
    }
    if (style.foregroundColor !== undefined) {
        fields.push("foregroundColor");
        if (style.foregroundColor !== null) {
            body["foregroundColor"] = optionalColorApi(style.foregroundColor, "style.foregroundColor");
        }
    }
    if (style.backgroundColor !== undefined) {
        fields.push("backgroundColor");
        if (style.backgroundColor !== null) {
            body["backgroundColor"] = optionalColorApi(style.backgroundColor, "style.backgroundColor");
        }
    }
    if (style.baselineOffset !== undefined) {
        fields.push("baselineOffset");
        if (style.baselineOffset !== null) {
            if (!VALID_BASELINE_OFFSETS.includes(style.baselineOffset)) {
                throw validationError("invalid_input", "Invalid style.baselineOffset: " + JSON.stringify(style.baselineOffset));
            }
            body["baselineOffset"] = style.baselineOffset;
        }
    }
    if (style.link !== undefined) {
        fields.push("link");
        if (style.link !== null) body["link"] = encodeLink(style.link);
    }
    return { body: body, fields: fields };
}

function encodeLink(link: Link): Record<string, unknown> {
    switch (link.kind) {
        case "url":
            return { url: validateHttpUrl(link.url, "link.url").url };
        case "relativeSlide":
            return { relativeLink: requireNonEmpty(link.relativeLink, "link.relativeLink") };
        case "pageObjectId":
            return { pageObjectId: requireObjectId(link.pageObjectId, "link.pageObjectId") };
        case "slideIndex":
            return { slideIndex: requireNonNegInt(link.slideIndex, "link.slideIndex") };
    }
}

function encodeTextRange(range: TextRangeInput): Record<string, unknown> {
    if (!VALID_TEXT_RANGE_TYPES.includes(range.type)) {
        throw validationError("invalid_range", "Invalid textRange.type: " + JSON.stringify(range.type));
    }
    const out: Record<string, unknown> = { type: range.type };
    if (range.type === "FIXED_RANGE") {
        if (range.startIndex === undefined || range.endIndex === undefined) {
            throw validationError("invalid_range", "FIXED_RANGE requires both startIndex and endIndex");
        }
        const start = requireNonNegInt(range.startIndex, "textRange.startIndex");
        const end = requireNonNegInt(range.endIndex, "textRange.endIndex");
        if (end <= start) {
            throw validationError("invalid_range", "textRange.endIndex must be greater than startIndex");
        }
        out["startIndex"] = start;
        out["endIndex"] = end;
    } else if (range.type === "FROM_START_INDEX") {
        if (range.startIndex === undefined) {
            throw validationError("invalid_range", "FROM_START_INDEX requires startIndex");
        }
        if (range.endIndex !== undefined) {
            throw validationError("invalid_range", "FROM_START_INDEX must not specify endIndex");
        }
        out["startIndex"] = requireNonNegInt(range.startIndex, "textRange.startIndex");
    } else {
        if (range.startIndex !== undefined || range.endIndex !== undefined) {
            throw validationError("invalid_range", "ALL textRange must not specify startIndex or endIndex");
        }
    }
    return out;
}

function encodeCellLocation(loc: TableCellLocationInput): Record<string, unknown> {
    return {
        rowIndex: requireNonNegInt(loc.rowIndex, "cellLocation.rowIndex"),
        columnIndex: requireNonNegInt(loc.columnIndex, "cellLocation.columnIndex"),
    };
}

function encodeElementProperties(
    pageObjectId: string,
    size: SizePt | undefined,
    transform: ElementTransformInput | undefined,
): Record<string, unknown> {
    const out: Record<string, unknown> = {
        pageObjectId: requireObjectId(pageObjectId, "pageObjectId"),
    };
    if (size !== undefined) {
        out["size"] = encodeSizePt(size, "size");
    }
    if (transform !== undefined) {
        out["transform"] = {
            scaleX: requireFinite(transform.scaleX ?? 1, "transform.scaleX"),
            scaleY: requireFinite(transform.scaleY ?? 1, "transform.scaleY"),
            translateX: requireFinite(transform.xPt ?? 0, "transform.xPt"),
            translateY: requireFinite(transform.yPt ?? 0, "transform.yPt"),
            unit: "PT",
        };
    }
    return out;
}

function requireBothDimensions(size: SizePt, label: string): void {
    if (size.widthPt === undefined || size.heightPt === undefined) {
        throw validationError("invalid_input", label + " requires both widthPt and heightPt");
    }
}

function encodeSizePt(size: SizePt, label: string): Record<string, unknown> {
    if (size.widthPt === undefined && size.heightPt === undefined) {
        throw validationError("invalid_input", label + " must specify widthPt or heightPt");
    }
    const out: Record<string, unknown> = {};
    if (size.widthPt !== undefined) {
        const w = requireFinite(size.widthPt, label + ".widthPt");
        if (w <= 0) throw validationError("invalid_input", label + ".widthPt must be positive");
        out["width"] = { magnitude: w, unit: "PT" };
    }
    if (size.heightPt !== undefined) {
        const h = requireFinite(size.heightPt, label + ".heightPt");
        if (h <= 0) throw validationError("invalid_input", label + ".heightPt must be positive");
        out["height"] = { magnitude: h, unit: "PT" };
    }
    return out;
}

// ---------------------------------------------------------------------------
// Primitive URL, color, and numeric validation helpers
// ---------------------------------------------------------------------------

// Accept strictly `/presentation/d/<id>(/...)` (rejecting `/presentation/d/e/...` published URLs)
// or `/presentation/u/<digits>/d/<id>(/...)`.
function extractSlidesPathId(path: string): string | null {
    const parts = path.split("/");
    let idIndex = -1;
    if (parts.length >= 4 && parts[1] === "presentation" && parts[2] === "d") {
        idIndex = 3;
    } else if (
        parts.length >= 6
        && parts[1] === "presentation"
        && parts[2] === "u"
        && DIGITS_PATTERN.test(parts[3])
        && parts[4] === "d"
    ) {
        idIndex = 5;
    }
    if (idIndex < 0) return null;
    const candidate = parts[idIndex];
    // `/presentation/d/e/<published-id>/pub` is a published web view, not a presentation ID.
    if (candidate === "e" && parts.length > idIndex + 1) {
        return null;
    }
    return PRESENTATION_ID_PATTERN.test(candidate) ? candidate : null;
}

function validateObjectIdList(ids: string[], label: string): string[] {
    if (ids.length === 0) {
        throw validationError("invalid_input", label + " cannot be empty");
    }
    const out: string[] = [];
    for (const id of ids) {
        out.push(requireObjectId(id, label + " entry"));
    }
    return out;
}

function validateHttpUrl(raw: string, label: string): { url: string; host: string } {
    const trimmed = raw.trim();
    const parsed = parseUrlOrThrow(trimmed, "invalid_input", "Invalid URL for " + label + ": " + JSON.stringify(raw));
    const proto = parsed.protocol.toLowerCase();
    if (proto !== "https" && proto !== "http") {
        throw validationError("invalid_input", label + " must use http or https scheme");
    }
    const host = parsed.host.toLowerCase();
    if (host.length === 0) {
        throw validationError("invalid_input", label + " must include a host");
    }
    return { url: trimmed, host: host };
}

function parseUrlOrThrow(
    raw: string,
    code: string,
    message: string,
): { protocol: string; host: string; port?: number; path: string } {
    try {
        const parsed = parse(raw);
        return {
            protocol: parsed.protocol,
            host: parsed.host,
            port: parsed.port,
            path: parsed.path,
        };
    } catch (_err) {
        throw validationError(code, message);
    }
}

function optionalColorApi(input: ColorHex, label: string): Record<string, unknown> {
    const s = input.trim();
    let red = 0;
    let green = 0;
    let blue = 0;
    if (HEX_LONG.test(s)) {
        red = parseInt(s.slice(1, 3), 16) / 255;
        green = parseInt(s.slice(3, 5), 16) / 255;
        blue = parseInt(s.slice(5, 7), 16) / 255;
    } else if (HEX_SHORT.test(s)) {
        const r = s.slice(1, 2);
        const g = s.slice(2, 3);
        const b = s.slice(3, 4);
        red = parseInt(r + r, 16) / 255;
        green = parseInt(g + g, 16) / 255;
        blue = parseInt(b + b, 16) / 255;
    } else {
        throw validationError("invalid_color", "Expected CSS hex color (#RGB or #RRGGBB) for " + label + ", got " + JSON.stringify(input));
    }
    return { opaqueColor: { rgbColor: { red: red, green: green, blue: blue } } };
}

function requireNonEmpty(value: string, label: string): string {
    const trimmed = value.trim();
    if (trimmed.length === 0) {
        throw validationError("invalid_input", label + " cannot be empty");
    }
    return trimmed;
}

function requireNonNegInt(value: number, label: string): number {
    if (!Number.isSafeInteger(value) || value < 0) {
        throw validationError("invalid_input", label + " must be a non-negative integer, got " + value.toString());
    }
    return value;
}

function requirePosInt(value: number, label: string): number {
    if (!Number.isSafeInteger(value) || value < 1) {
        throw validationError("invalid_input", label + " must be a positive integer, got " + value.toString());
    }
    return value;
}

function requireFinite(value: number, label: string): number {
    if (!Number.isFinite(value)) {
        throw validationError("invalid_input", label + " must be a finite number");
    }
    return value;
}
