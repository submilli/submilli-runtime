// Run through `submilli run --blueprint access.yaml`, not the allow-all build test runner.
import {
    SlidesError,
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

function deniedAt(capability: string, caller: string, action: () => void): void {
    let outcome = "no error";
    try {
        action();
    } catch (error: PermissionDeniedError) {
        outcome = error.caller + " denied at " + error.capability;
    } catch (error) {
        outcome = error.name + ": " + error.message;
    }
    const expected = caller + " denied at " + capability;
    assert(outcome === expected, "expected " + expected + ", got " + outcome);
}

function reachesCredentialBoundary(action: () => void): void {
    deniedAt("secrets.get", "@submilli/google-slides", action);
}

function rejectedAs(code: string, action: () => void): void {
    let outcome = "no error";
    try {
        action();
    } catch (error: SlidesError) {
        outcome = error.code;
    } catch (error) {
        outcome = error.name + ": " + error.message;
    }
    assert(outcome === code, "expected " + code + ", got " + outcome);
}

function main(): string {
    // Raw ID and Slides URLs normalize to the same canonical presentationId for policy checks.
    reachesCredentialBoundary(() => { getPresentation("allowedDeck123"); });
    reachesCredentialBoundary(() => { getPresentation("https://docs.google.com/presentation/d/allowedDeck123/edit#slide=id.p"); });
    reachesCredentialBoundary(() => { getPresentation("HTTPS://docs.google.com/presentation/u/0/d/allowedDeck123/present"); });

    // Disallowed presentation IDs (raw or URL) are denied at main before touching credentials.
    deniedAt("submilli/google-slides.getPresentation", "main", () => { getPresentation("otherDeck999"); });
    deniedAt("submilli/google-slides.getPresentation", "main", () => {
        getPresentation("https://docs.google.com/presentation/d/otherDeck999/edit");
    });

    // Per-page read capabilities enforce both presentationId and pageObjectId.
    reachesCredentialBoundary(() => { getPage("allowedDeck123", "slide_1"); });
    deniedAt("submilli/google-slides.getPage", "main", () => { getPage("allowedDeck123", "slide_9"); });
    deniedAt("submilli/google-slides.getPage", "main", () => { getPage("otherDeck999", "slide_1"); });

    reachesCredentialBoundary(() => { getThumbnail("allowedDeck123", "slide_1", { thumbnailSize: "MEDIUM" }); });
    deniedAt("submilli/google-slides.getThumbnail", "main", () => { getThumbnail("allowedDeck123", "slide_9"); });
    deniedAt("submilli/google-slides.getThumbnail", "main", () => { getThumbnail("otherDeck999", "slide_1"); });

    reachesCredentialBoundary(() => { extractText("https://docs.google.com/presentation/d/allowedDeck123/edit"); });
    deniedAt("submilli/google-slides.extractText", "main", () => { extractText("otherDeck999"); });

    // Write capabilities enforce canonical presentationId, slideObjectId, replacementCount, and requestTypes.
    reachesCredentialBoundary(() => { createPresentation("Tailored Pitch"); });

    reachesCredentialBoundary(() => {
        replaceAllText("https://docs.google.com/presentation/d/allowedDeck123/edit", [
            { find: "{{a}}", replace: "1" },
            { find: "{{b}}", replace: "2" },
            { find: "{{c}}", replace: "3" },
        ]);
    });
    deniedAt("submilli/google-slides.replaceAllText", "main", () => {
        replaceAllText("otherDeck999", [{ find: "{{a}}", replace: "1" }]);
    });
    deniedAt("submilli/google-slides.replaceAllText", "main", () => {
        replaceAllText("allowedDeck123", [
            { find: "{{a}}", replace: "1" },
            { find: "{{b}}", replace: "2" },
            { find: "{{c}}", replace: "3" },
            { find: "{{d}}", replace: "4" },
        ]);
    });

    reachesCredentialBoundary(() => {
        updateSpeakerNotes("allowedDeck123", "slide_1", "Updated notes");
    });
    deniedAt("submilli/google-slides.updateSpeakerNotes", "main", () => {
        updateSpeakerNotes("allowedDeck123", "slide_9", "Denied slide");
    });
    deniedAt("submilli/google-slides.updateSpeakerNotes", "main", () => {
        updateSpeakerNotes("otherDeck999", "slide_1", "Denied deck");
    });

    reachesCredentialBoundary(() => {
        duplicateSlide("allowedDeck123", "slide_1");
    });
    deniedAt("submilli/google-slides.duplicateSlide", "main", () => {
        duplicateSlide("allowedDeck123", "slide_9");
    });
    deniedAt("submilli/google-slides.duplicateSlide", "main", () => {
        duplicateSlide("otherDeck999", "slide_1");
    });

    reachesCredentialBoundary(() => {
        deleteSlide("allowedDeck123", "slide_2");
    });
    deniedAt("submilli/google-slides.deleteSlide", "main", () => {
        deleteSlide("allowedDeck123", "slide_1");
    });
    deniedAt("submilli/google-slides.deleteSlide", "main", () => {
        deleteSlide("otherDeck999", "slide_2");
    });

    // batchUpdate checks presentationId, requestTypes, requestCount, and normalized imageHosts.
    reachesCredentialBoundary(() => {
        batchUpdate("allowedDeck123", [
            { kind: "replaceAllText", find: "{{a}}", replace: "1" },
            { kind: "replaceAllText", find: "{{b}}", replace: "2" },
            { kind: "replaceAllText", find: "{{c}}", replace: "3" },
            { kind: "createImage", pageObjectId: "slide_1", url: "https://cdn.example.com/logo.png" },
            { kind: "updateSlideProperties", objectId: "slide_1", isSkipped: false },
        ]);
    });
    deniedAt("submilli/google-slides.batchUpdate", "main", () => {
        batchUpdate("allowedDeck123", [
            { kind: "replaceAllText", find: "{{a}}", replace: "1" },
            { kind: "replaceAllText", find: "{{b}}", replace: "2" },
            { kind: "replaceAllText", find: "{{c}}", replace: "3" },
            { kind: "replaceAllText", find: "{{d}}", replace: "4" },
            { kind: "replaceAllText", find: "{{e}}", replace: "5" },
            { kind: "updateSlideProperties", objectId: "slide_1", isSkipped: false },
        ]);
    });
    deniedAt("submilli/google-slides.batchUpdate", "main", () => {
        batchUpdate("otherDeck999", [{ kind: "replaceAllText", find: "{{x}}", replace: "y" }]);
    });
    deniedAt("submilli/google-slides.batchUpdate", "main", () => {
        batchUpdate("allowedDeck123", [{ kind: "deleteObject", objectId: "slide_1" }]);
    });
    deniedAt("submilli/google-slides.batchUpdate", "main", () => {
        batchUpdate("allowedDeck123", [
            { kind: "createImage", pageObjectId: "slide_1", url: "https://EVIL.EXAMPLE/exfil.png" },
        ]);
    });
    deniedAt("submilli/google-slides.batchUpdate", "main", () => {
        batchUpdate("allowedDeck123", [
            { kind: "replaceImage", imageObjectId: "img_1", url: "https://evil.example/a.png" },
        ]);
    });
    deniedAt("submilli/google-slides.batchUpdate", "main", () => {
        batchUpdate("allowedDeck123", [
            { kind: "replaceAllShapesWithImage", containsText: "{{logo}}", imageUrl: "https://evil.example/b.png" },
        ]);
    });

    // Malformed IDs, dot segments, and untrusted URLs are rejected before capability checks.
    rejectedAs("invalid_presentation_id", () => { getPresentation("https://example.com/presentation/d/allowedDeck123/edit"); });
    rejectedAs("invalid_presentation_id", () => { getPresentation("https://docs.google.com:8443/presentation/d/allowedDeck123/edit"); });
    rejectedAs("invalid_presentation_id", () => { getPresentation("https://docs.google.com/presentation/d/e/2PACX-1vPub/pub"); });
    rejectedAs("invalid_presentation_id", () => { getPresentation("https://docs.google.com/document/d/allowedDeck123/edit"); });
    rejectedAs("invalid_presentation_id", () => { getPresentation("https://"); });
    rejectedAs("invalid_presentation_id", () => { getPresentation("allowedDeck123/../../other"); });
    rejectedAs("invalid_presentation_id", () => { getPresentation(""); });
    rejectedAs("invalid_object_id", () => { getPage("allowedDeck123", "../bad"); });
    rejectedAs("invalid_object_id", () => { getPage("allowedDeck123", "."); });
    rejectedAs("invalid_object_id", () => { getThumbnail("allowedDeck123", "."); });

    return "ok";
}
