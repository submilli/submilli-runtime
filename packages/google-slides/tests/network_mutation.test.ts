import { label } from "submilli:test";
import secrets from "submilli:secrets";
import { patch } from "submilli:http";
import {
    batchUpdate,
    createPresentation,
    deleteSlide,
    duplicateSlide,
    extractText,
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
                text: "Hello {{CUSTOMER}}",
            },
        ]);

        const rep = replaceAllText(presentationId, [
            { find: "{{CUSTOMER}}", replace: "Submilli", matchCase: true },
        ]);
        assert(rep.totalOccurrencesChanged === 1, "replaced placeholder");

        const notesRes = updateSpeakerNotes(presentationId, firstSlideId, "Presenter talking points");
        assert(notesRes.speakerNotesObjectId.length > 0, "speaker notes updated");

        const dup = duplicateSlide(presentationId, firstSlideId);
        assert(dup.newSlideObjectId.length > 0, "slide duplicated");

        const page = getPage(presentationId, dup.newSlideObjectId);
        assert(page !== null, "duplicated slide readable via getPage");

        const thumb = getThumbnail(presentationId, firstSlideId, { thumbnailSize: "SMALL" });
        assert(thumb !== null && thumb.contentUrl.length > 0, "thumbnail fetched");

        const extracted = extractText(presentationId);
        assert(extracted !== null && extracted.plainText.includes("Hello Submilli"), "extractText reflects updates");
        assert(extracted !== null && extracted.plainText.includes("Presenter talking points"), "extractText includes speaker notes");

        deleteSlide(presentationId, dup.newSlideObjectId);

        const afterDelete = getPresentation("https://docs.google.com/presentation/d/" + presentationId + "/edit");
        assert(afterDelete !== null && afterDelete.slides.length === 1, "deleted duplicated slide");
    } finally {
        if (presentationId !== undefined) {
            bestEffortTrashViaDrive(presentationId, token);
        }
    }
}
