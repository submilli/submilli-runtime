import { label } from "submilli:test";
import secrets from "submilli:secrets";
import { patch } from "submilli:http";
import {
    batchUpdate,
    createPresentation,
    deleteSlide,
    duplicateSlide,
    extractText,
    findText,
    getPage,
    getPresentation,
    getThumbnail,
    replaceAllText,
    updateSpeakerNotes,
} from "@submilli/google-slides";

function bestEffortTrashViaDrive(presentationId: string, token: string): void {
    try {
        const headers = new Map<string, string>();
        headers.set("Authorization", "Bearer " + token);
        patch("https://www.googleapis.com/drive/v3/files/" + presentationId, { trashed: true }, headers);
    } catch (_err) {
        // Token may only have Slides scope without Drive write access; ignore cleanup error.
    }
}

function main(): void {
    label("live Google Slides create, replaceAllText, speaker notes, duplicate/delete slide, and thumbnail");
    const token = secrets.get("GOOGLE_ACCESS_TOKEN");
    if (token === undefined) return;
    if (secrets.get("GOOGLE_LIVE_MUTATIONS") !== "true") return;

    const stamp = Temporal.Now.instant().epochMilliseconds.toString();
    let presentationId: string | undefined;
    try {
        const created = createPresentation("Submilli Google Slides Test " + stamp);
        presentationId = created.presentationId;
        assert(presentationId.length > 0, "created presentation has ID");
        assert(created.slides.length >= 1, "created presentation has at least one slide");
        const firstSlideId = created.slides[0].objectId;

        batchUpdate(presentationId, [
            {
                kind: "createShape",
                objectId: "submilli_box_1",
                shapeType: "TEXT_BOX",
                pageObjectId: firstSlideId,
                size: { widthPt: 300, heightPt: 80 },
                transform: { xPt: 50, yPt: 50 },
            },
            {
                kind: "insertText",
                objectId: "submilli_box_1",
                text: "Hello {{CUSTOMER}}\nSecond bullet",
            },
            {
                kind: "updateTextStyle",
                objectId: "submilli_box_1",
                textRange: { type: "FIXED_RANGE", startIndex: 0, endIndex: 5 },
                style: {
                    bold: true,
                    italic: true,
                    underline: true,
                    fontFamily: "Arial",
                    fontSizePt: 18,
                    foregroundColor: "#1a73e8",
                    backgroundColor: "#f1f3f4",
                    baselineOffset: "NONE",
                    link: { kind: "url", url: "https://submilli.ai" },
                },
            },
            {
                kind: "createParagraphBullets",
                objectId: "submilli_box_1",
                bulletPreset: "BULLET_DISC_CIRCLE_SQUARE",
                textRange: { type: "FROM_START_INDEX", startIndex: 19 },
            },
            {
                kind: "updatePageElementAltText",
                objectId: "submilli_box_1",
                title: "Greeting box",
                description: "Contains customer placeholder",
            },
            {
                kind: "createTable",
                objectId: "submilli_tbl_1",
                pageObjectId: firstSlideId,
                rows: 2,
                columns: 2,
                size: { widthPt: 300, heightPt: 100 },
                transform: { xPt: 50, yPt: 160 },
            },
            {
                kind: "insertText",
                objectId: "submilli_tbl_1",
                cellLocation: { rowIndex: 0, columnIndex: 0 },
                text: "Metric",
            },
            {
                kind: "insertText",
                objectId: "submilli_tbl_1",
                cellLocation: { rowIndex: 1, columnIndex: 0 },
                text: "Latency",
            },
            {
                kind: "insertTableRows",
                tableObjectId: "submilli_tbl_1",
                cellLocation: { rowIndex: 1, columnIndex: 0 },
                insertBelow: true,
                number: 1,
            },
            {
                kind: "insertTableColumns",
                tableObjectId: "submilli_tbl_1",
                cellLocation: { rowIndex: 0, columnIndex: 1 },
                insertRight: true,
                number: 1,
            },
            {
                kind: "deleteTableRow",
                tableObjectId: "submilli_tbl_1",
                cellLocation: { rowIndex: 2, columnIndex: 0 },
            },
            {
                kind: "deleteTableColumn",
                tableObjectId: "submilli_tbl_1",
                cellLocation: { rowIndex: 0, columnIndex: 2 },
            },
        ]);

        // Clear style fields with null + delete bullets + deleteText range.
        batchUpdate(presentationId, [
            {
                kind: "updateTextStyle",
                objectId: "submilli_box_1",
                textRange: { type: "FIXED_RANGE", startIndex: 0, endIndex: 5 },
                style: { link: null, backgroundColor: null },
            },
            {
                kind: "deleteParagraphBullets",
                objectId: "submilli_box_1",
                textRange: { type: "ALL" },
            },
        ]);

        const rep = replaceAllText(presentationId, [
            { find: "{{CUSTOMER}}", replace: "Submilli", matchCase: true },
        ]);
        assert(rep.totalOccurrencesChanged === 1, "replaced placeholder");

        const notesRes = updateSpeakerNotes(presentationId, firstSlideId, "Presenter talking points");
        assert(notesRes.speakerNotesObjectId.length > 0, "speaker notes updated");

        // Overwrite non-empty notes, then clear to empty, then no-op clear again.
        const notesClear = updateSpeakerNotes(presentationId, firstSlideId, "");
        assert(notesClear.revisionId.length > 0, "clearing non-empty notes returns revisionId");
        const notesNoop = updateSpeakerNotes(presentationId, firstSlideId, "");
        assert(notesNoop.revisionId.length > 0, "no-op empty notes returns revisionId");
        const notesRestore = updateSpeakerNotes(presentationId, firstSlideId, "Presenter talking points");
        assert(notesRestore.revisionId.length > 0, "restoring notes returns revisionId");

        const dup = duplicateSlide(presentationId, firstSlideId);
        assert(dup.newSlideObjectId.length > 0, "slide duplicated");

        const createdSlide = batchUpdate(presentationId, [
            { kind: "createSlide", objectId: "submilli_slide_new", predefinedLayout: "TITLE_AND_BODY" },
            { kind: "updateSlideProperties", objectId: "submilli_slide_new", isSkipped: true },
            { kind: "updateSlidesPosition", slideObjectIds: ["submilli_slide_new"], insertionIndex: 0 },
        ]);
        assert(createdSlide.replies[0].kind === "createSlide" && createdSlide.replies[0].objectId === "submilli_slide_new", "createSlide reply decoded");

        const page = getPage(presentationId, dup.newSlideObjectId);
        assert(page !== null, "duplicated slide readable via getPage");

        const thumb = getThumbnail(presentationId, firstSlideId, { mimeType: "PNG", thumbnailSize: "WIDTH2000_PX" });
        assert(thumb !== null && thumb.contentUrl.length > 0 && thumb.width > 0, "thumbnail fetched with WIDTH2000_PX");

        const extracted = extractText(presentationId);
        assert(extracted !== null && extracted.plainText.includes("Hello Submilli"), "extractText reflects updates");
        assert(extracted !== null && extracted.plainText.includes("Presenter talking points"), "extractText includes speaker notes");
        assert(extracted !== null && extracted.plainText.includes("Latency"), "extractText includes table text");

        deleteSlide(presentationId, dup.newSlideObjectId);
        deleteSlide(presentationId, "submilli_slide_new");

        const afterDelete = getPresentation("https://docs.google.com/presentation/d/" + presentationId + "/edit");
        assert(afterDelete !== null && afterDelete.slides.length === 1, "deleted duplicated and created slides");
        if (afterDelete !== null) {
            const matches = findText(afterDelete, "Latency");
            assert(
                matches.length === 1
                && matches[0].objectId === "submilli_tbl_1"
                && matches[0].cellLocation?.rowIndex === 1
                && matches[0].cellLocation.columnIndex === 0,
                "findText locates table cell span on live presentation",
            );
            batchUpdate(presentationId, [
                {
                    kind: "deleteText",
                    objectId: matches[0].objectId,
                    cellLocation: matches[0].cellLocation,
                    textRange: {
                        type: "FIXED_RANGE",
                        startIndex: matches[0].startIndex,
                        endIndex: matches[0].endIndex,
                    },
                },
            ]);
        }
    } finally {
        if (presentationId !== undefined) {
            bestEffortTrashViaDrive(presentationId, token);
        }
    }
}
