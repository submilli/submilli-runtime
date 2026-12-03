import { label } from "submilli:test";
import secrets from "submilli:secrets";
import { extractText, getPresentation, toMarkdown } from "@submilli/google-slides";

function main(): void {
    label("live Slides read when GOOGLE_ACCESS_TOKEN is available");
    if (secrets.get("GOOGLE_ACCESS_TOKEN") === undefined) return;

    const missing = getPresentation("submilli_nonexistent_presentation_id_000000000000");
    assert(missing === null, "missing presentation returns null");

    const testPresentationId = secrets.get("GOOGLE_SLIDES_TEST_PRESENTATION_ID");
    if (testPresentationId !== undefined && testPresentationId.length > 0) {
        const deck = getPresentation(testPresentationId);
        assert(deck !== null, "configured test presentation exists");
        if (deck !== null) {
            assert(deck.presentationId.length > 0, "presentationId is populated");
            assert(toMarkdown(deck).length >= 0, "markdown renders");
        }
        const extracted = extractText(testPresentationId);
        assert(extracted !== null, "extractText succeeds");
    }
}
