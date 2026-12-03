import { label } from "submilli:test";
import secrets from "submilli:secrets";
import {
    Presentation,
    SlideUpdate,
    SlidesError,
    batchUpdate,
    createPresentation,
    deleteSlide,
    duplicateSlide,
    extractPresentationText,
    extractText,
    findText,
    getPage,
    getPresentation,
    getSlide,
    getSpeakerNotes,
    getThumbnail,
    replaceAllText,
    toMarkdown,
    updateSpeakerNotes,
} from "@submilli/google-slides";

function samplePresentation(): Presentation {
    return {
        presentationId: "deck-123",
        title: "Acme Q4 Pitch",
        revisionId: "rev-1",
        locale: "en",
        pageSize: { widthPt: 720, heightPt: 405 },
        slides: [
            {
                objectId: "slide_1",
                pageType: "SLIDE",
                pageElements: [
                    {
                        objectId: "title_1",
                        content: {
                            kind: "shape",
                            shape: {
                                shapeType: "TEXT_BOX",
                                placeholder: { type: "TITLE" },
                                plainText: "Why Submilli",
                                text: {
                                    plainText: "Why Submilli",
                                    textElements: [
                                        { startIndex: 0, endIndex: 13, content: { kind: "textRun", text: "Why Submilli\n", style: { bold: true } } },
                                    ],
                                },
                            },
                        },
                    },
                    {
                        objectId: "group_1",
                        content: {
                            kind: "elementGroup",
                            children: [
                                {
                                    objectId: "body_1",
                                    content: {
                                        kind: "shape",
                                        shape: {
                                            shapeType: "TEXT_BOX",
                                            plainText: "Status: On Track Now",
                                            text: {
                                                plainText: "Status: On Track Now",
                                                textElements: [
                                                    { startIndex: 0, endIndex: 8, content: { kind: "textRun", text: "Status: ", style: { bold: true } } },
                                                    { startIndex: 8, endIndex: 21, content: { kind: "textRun", text: "On Track Now\n", style: {} } },
                                                ],
                                            },
                                        },
                                    },
                                },
                            ],
                        },
                    },
                    {
                        objectId: "table_1",
                        content: {
                            kind: "table",
                            table: {
                                rows: 2,
                                columns: 2,
                                tableRows: [
                                    {
                                        tableCells: [
                                            {
                                                rowIndex: 0,
                                                columnIndex: 0,
                                                rowSpan: 1,
                                                columnSpan: 1,
                                                plainText: "Metric",
                                                text: {
                                                    plainText: "Metric",
                                                    textElements: [{ startIndex: 0, endIndex: 7, content: { kind: "textRun", text: "Metric\n", style: {} } }],
                                                },
                                            },
                                            { rowIndex: 0, columnIndex: 1, rowSpan: 1, columnSpan: 1, plainText: "Value" },
                                        ],
                                    },
                                    {
                                        tableCells: [
                                            {
                                                rowIndex: 1,
                                                columnIndex: 0,
                                                rowSpan: 1,
                                                columnSpan: 1,
                                                plainText: "Latency\u000bMetric",
                                                text: {
                                                    plainText: "Latency\u000bMetric",
                                                    textElements: [{ startIndex: 0, endIndex: 15, content: { kind: "textRun", text: "Latency\u000bMetric\n", style: {} } }],
                                                },
                                            },
                                            { rowIndex: 1, columnIndex: 1, rowSpan: 1, columnSpan: 1, plainText: "< 1ms" },
                                        ],
                                    },
                                ],
                            },
                        },
                    },
                ],
                slideProperties: {
                    isSkipped: false,
                    notesPage: {
                        objectId: "notes_page_1",
                        pageType: "NOTES",
                        notesProperties: { speakerNotesObjectId: "notes_shape_1" },
                        pageElements: [
                            {
                                objectId: "notes_shape_1",
                                content: {
                                    kind: "shape",
                                    shape: {
                                        shapeType: "TEXT_BOX",
                                        placeholder: { type: "BODY" },
                                        plainText: "Emphasize semantic permissions.",
                                        text: {
                                            plainText: "Emphasize semantic permissions.",
                                            textElements: [
                                                { startIndex: 0, endIndex: 32, content: { kind: "textRun", text: "Emphasize semantic permissions.\n", style: {} } },
                                            ],
                                        },
                                    },
                                },
                            },
                        ],
                    },
                },
            },
            {
                objectId: "slide_2",
                pageType: "SLIDE",
                pageElements: [
                    {
                        objectId: "word_1",
                        content: { kind: "wordArt", renderedText: "Appendix" },
                    },
                ],
                slideProperties: {
                    isSkipped: true,
                },
            },
        ],
        masters: [],
        layouts: [],
    };
}

function failure(action: () => void): string {
    try {
        action();
    } catch (e) {
        if (e instanceof SlidesError) return e.code;
        return "unexpected";
    }
    return "none";
}

function main(): void {
    label("SlidesError preserves stable fields");
    const err = new SlidesError("PERMISSION_DENIED", "forbidden", 403);
    assert(err.code === "PERMISSION_DENIED", "code preserved");
    assert(err.status === 403, "status preserved");
    assert(err.name === "SlidesError", "name preserved");

    label("pure presentation helpers inspect slides, speaker notes, text, markdown, and spans");
    const deck = samplePresentation();
    assert(getSlide(deck, 0)?.objectId === "slide_1", "getSlide by index");
    assert(getSlide(deck, "slide_2")?.objectId === "slide_2", "getSlide by objectId");
    assert(getSlide(deck, -1) === null, "getSlide rejects negative index");
    assert(getSlide(deck, 99) === null, "getSlide rejects out-of-range index");
    assert(getSlide(deck, "missing") === null, "getSlide returns null for missing objectId");

    const notes1 = getSpeakerNotes(deck.slides[0]);
    assert(notes1.speakerNotesObjectId === "notes_shape_1", "speakerNotesObjectId extracted");
    assert(notes1.text === "Emphasize semantic permissions.", "speaker notes text extracted");
    const notes2 = getSpeakerNotes(deck.slides[1]);
    assert(notes2.speakerNotesObjectId === undefined && notes2.text === "", "missing notes page yields empty notes");

    const extracted = extractPresentationText(deck);
    assert(extracted.presentationId === "deck-123", "presentationId preserved");
    assert(extracted.slides.length === 2, "two slides extracted");
    assert(extracted.slides[0].slideNumber === 1 && extracted.slides[0].title === "Why Submilli", "title extracted from TITLE placeholder");
    assert(extracted.slides[0].texts.includes("Status: On Track Now"), "grouped shape text extracted");
    assert(extracted.slides[0].tables.length === 1 && extracted.slides[0].tables[0][1][1] === "< 1ms", "table extracted");
    assert(extracted.slides[0].speakerNotes === "Emphasize semantic permissions.", "speaker notes included");
    assert(extracted.slides[1].isSkipped === true && extracted.slides[1].title === "Appendix", "wordArt fallback title and isSkipped preserved");
    assert(extracted.plainText.includes("Speaker notes:\nEmphasize semantic permissions."), "plainText includes speaker notes");

    const md = toMarkdown(deck);
    assert(md.includes("# Acme Q4 Pitch"), "markdown includes presentation title");
    assert(md.includes("## Slide 1: Why Submilli"), "markdown includes slide heading");
    assert(md.includes("| Metric | Value |"), "markdown renders table");
    assert(md.includes("| Latency Metric | < 1ms |"), "markdown normalizes vertical tab in table cells");
    assert(md.includes("> Emphasize semantic permissions."), "markdown renders speaker notes");
    assert(md.includes("## Slide 2: Appendix (skipped)"), "markdown marks skipped slides");

    // Cross-run search ("Status: On Track" spans two textRuns inside a grouped shape)
    const crossRun = findText(deck, "Status: On Track");
    assert(crossRun.length === 1, "finds text across styled runs inside group");
    assert(crossRun[0].objectId === "body_1", "preserves shape objectId");
    assert(crossRun[0].cellLocation === undefined, "shape match has no cellLocation");
    assert(crossRun[0].startIndex === 0 && crossRun[0].endIndex === 16, "preserves exact UTF-16 span");
    assert(crossRun[0].inSpeakerNotes === false, "marks slide element as not speaker notes");

    // Table cell search populates cellLocation for batchUpdate compatibility
    const tableHits = findText(deck, "Metric");
    assert(tableHits.length === 2, "finds Metric in both table cells");
    assert(tableHits[0].objectId === "table_1" && tableHits[0].cellLocation?.rowIndex === 0 && tableHits[0].cellLocation?.columnIndex === 0, "first cellLocation is (0,0)");
    assert(tableHits[1].objectId === "table_1" && tableHits[1].cellLocation?.rowIndex === 1 && tableHits[1].cellLocation?.columnIndex === 0 && tableHits[1].startIndex === 8 && tableHits[1].endIndex === 14, "second cellLocation is (1,0) with exact span");

    // Unicode/UTF-16 findText: surrogate pairs, lone-surrogate rejection, case expansion, Greek sigma
    const unicodeDeck: Presentation = {
        presentationId: "u1",
        title: "Unicode",
        revisionId: "r1",
        slides: [{
            objectId: "s1",
            pageType: "SLIDE",
            pageElements: [{
                objectId: "u_box",
                content: {
                    kind: "shape",
                    shape: {
                        shapeType: "TEXT_BOX",
                        plainText: "\u0130 🚀ΟΔΟΣ ΟΔΟΣΑ",
                        text: {
                            plainText: "\u0130 🚀ΟΔΟΣ ΟΔΟΣΑ",
                            textElements: [
                                { startIndex: 0, endIndex: 15, content: { kind: "textRun", text: "\u0130 🚀ΟΔΟΣ ΟΔΟΣΑ\n", style: {} } },
                            ],
                        },
                    },
                },
            }],
        }],
        masters: [],
        layouts: [],
    };
    const greekHits = findText(unicodeDeck, "οδος", { matchCase: false });
    assert(greekHits.length === 2 && greekHits[0].startIndex === 4 && greekHits[0].endIndex === 8 && greekHits[1].startIndex === 9 && greekHits[1].endIndex === 13, "Greek sigma folding preserves UTF-16 offsets after surrogate pair");
    assert(findText(unicodeDeck, "\ud83d", { matchCase: true }).length === 0, "lone high surrogate does not split emoji");
    assert(findText(unicodeDeck, "i", { matchCase: false }).length === 0, "does not partially match inside expanded \\u0130");

    // Case-insensitive search including speaker notes
    assert(findText(deck, "semantic permissions").length === 0, "speaker notes excluded by default");
    const notesHits = findText(deck, "SEMANTIC PERMISSIONS", { matchCase: false, includeSpeakerNotes: true });
    assert(notesHits.length === 1 && notesHits[0].inSpeakerNotes === true && notesHits[0].objectId === "notes_shape_1", "finds text in speaker notes when enabled");
    assert(findText(deck, "Why", { slideObjectId: "slide_2" }).length === 0, "slideObjectId filter restricts search");
    assert(findText(deck, "").length === 0, "empty query returns empty");

    label("validation rejects bad IDs, URLs, colors, ranges, and empty inputs before network");
    assert(failure(() => { getPresentation(""); }) === "invalid_presentation_id", "empty id rejected");
    assert(failure(() => { getPresentation("https://"); }) === "invalid_presentation_id", "malformed URL rejected");
    assert(failure(() => { getPresentation("http://docs.google.com/presentation/d/abc/edit"); }) === "invalid_presentation_id", "http scheme rejected");
    assert(failure(() => { getPresentation("https://docs.google.com:8443/presentation/d/abc/edit"); }) === "invalid_presentation_id", "non-default port rejected");
    assert(failure(() => { getPresentation("https://docs.google.com/presentation/d/e/2PACX-1vPublished/pub"); }) === "invalid_presentation_id", "published /d/e/ URL rejected");
    assert(failure(() => { getPresentation("https://docs.google.com/presentation/u/0/d/e/2PACX-1vPublished/pub"); }) === "invalid_presentation_id", "published /u/0/d/e/ URL rejected");
    assert(failure(() => { getPresentation("https://docs.google.com/document/d/abc/edit"); }) === "invalid_presentation_id", "Google Docs URL rejected");
    assert(failure(() => { getPresentation("https://evil.example/presentation/d/abc/edit"); }) === "invalid_presentation_id", "non-google host rejected");
    assert(failure(() => { getPresentation("../secret"); }) === "invalid_presentation_id", "path traversal rejected");

    assert(failure(() => { getPage("deck1", ""); }) === "invalid_object_id", "empty pageObjectId rejected");
    assert(failure(() => { getPage("deck1", "."); }) === "invalid_object_id", "single-dot pageObjectId rejected");
    assert(failure(() => { getPage("deck1", "a/b"); }) === "invalid_object_id", "slash in pageObjectId rejected");
    assert(failure(() => { getPage("deck1", "a..b"); }) === "invalid_object_id", "dot-dot in pageObjectId rejected");
    assert(failure(() => { createPresentation("   "); }) === "invalid_input", "blank title rejected");
    assert(failure(() => { createPresentation("Deck", { locale: "   " }); }) === "invalid_input", "blank locale rejected");
    assert(failure(() => { createPresentation("Deck", { pageSize: { widthPt: 720 } }); }) === "invalid_input", "partial pageSize rejected");
    assert(failure(() => { createPresentation("Deck", { pageSize: { widthPt: -10, heightPt: 400 } }); }) === "invalid_input", "negative pageSize rejected");
    assert(failure(() => { createPresentation("Deck", { pageSize: { widthPt: Number.NaN, heightPt: 400 } }); }) === "invalid_input", "NaN pageSize rejected");

    assert(failure(() => { replaceAllText("deck1", []); }) === "empty_updates", "empty replacements rejected");
    assert(failure(() => { replaceAllText("deck1", [{ find: "", replace: "x" }]); }) === "invalid_input", "empty find rejected");
    assert(failure(() => { replaceAllText("deck1", [{ find: "a", replace: "b" }], { pageObjectIds: [] }); }) === "invalid_input", "empty pageObjectIds rejected");
    assert(failure(() => { replaceAllText("deck1", [{ find: "a", replace: "b" }], { requiredRevisionId: "   " }); }) === "invalid_input", "blank requiredRevisionId rejected");

    assert(failure(() => { updateSpeakerNotes("deck1", "", "notes"); }) === "invalid_object_id", "empty slideObjectId rejected on updateSpeakerNotes");
    assert(failure(() => { duplicateSlide("deck1", "   "); }) === "invalid_object_id", "blank slideObjectId rejected on duplicateSlide");
    assert(failure(() => { duplicateSlide("deck1", "slide_1", { objectIds: [{ sourceObjectId: "bad/id", copyObjectId: "ok" }] }); }) === "invalid_object_id", "bad objectIds mapping key rejected");
    assert(failure(() => { deleteSlide("deck1", ""); }) === "invalid_object_id", "empty slideObjectId rejected on deleteSlide");

    assert(failure(() => { batchUpdate("deck1", []); }) === "empty_updates", "empty batchUpdate rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "updateTextStyle", objectId: "s1", style: {} }];
        batchUpdate("deck1", bad);
    }) === "empty_style_patch", "empty style patch rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "updateTextStyle", objectId: "s1", style: { foregroundColor: "not-hex" } }];
        batchUpdate("deck1", bad);
    }) === "invalid_color", "invalid hex color rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "updateTextStyle", objectId: "s1", style: { fontSizePt: 0 } }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "non-positive fontSizePt rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "deleteText", objectId: "s1", textRange: { type: "FIXED_RANGE", startIndex: 5, endIndex: 5 } }];
        batchUpdate("deck1", bad);
    }) === "invalid_range", "empty FIXED_RANGE rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "deleteText", objectId: "s1", textRange: { type: "ALL", startIndex: 0, endIndex: 5 } }];
        batchUpdate("deck1", bad);
    }) === "invalid_range", "ALL textRange with indices rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "deleteText", objectId: "s1", textRange: { type: "FROM_START_INDEX", startIndex: 1, endIndex: 5 } }];
        batchUpdate("deck1", bad);
    }) === "invalid_range", "FROM_START_INDEX with endIndex rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "insertText", objectId: "s1", text: "" }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "empty insertText.text rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "createShape", shapeType: "TEXT_BOX", pageObjectId: "s1", size: {} }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "empty size on createShape rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "createImage", pageObjectId: "s1", url: "https://example.com/a.png", size: {} }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "empty size on createImage rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "createSlide", predefinedLayout: "BLANK", layoutId: "lay_1" }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "createSlide with both predefinedLayout and layoutId rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "createImage", pageObjectId: "s1", url: "ftp://example.com/a.png" }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "non-http image url rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "createTable", pageObjectId: "s1", rows: 0, columns: 2 }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "zero table rows rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "raw", requestType: "123-bad!", payloadJson: "{}" }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "invalid raw requestType rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "raw", requestType: "delete_object", payloadJson: "{}" }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "snake_case raw requestType rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "raw", requestType: "DeleteObject", payloadJson: "{}" }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "PascalCase raw requestType rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "raw", requestType: "refreshSheetsChart", payloadJson: "not-json" }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "invalid raw payloadJson rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "raw", requestType: "refreshSheetsChart", payloadJson: "[]" }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "non-object raw payloadJson rejected");
    assert(failure(() => {
        const bad: SlideUpdate[] = [{ kind: "updatePageElementAltText", objectId: "img1" }];
        batchUpdate("deck1", bad);
    }) === "invalid_input", "updatePageElementAltText without title or description rejected");

    label("unbound access token is reported before any HTTP request");
    if (secrets.get("GOOGLE_ACCESS_TOKEN") === undefined) {
        assert(failure(() => { getPresentation("1abcDefGhiJkl"); }) === "missing_token", "missing token for raw ID");
        assert(failure(() => { getPresentation("https://docs.google.com/presentation/d/1abcDefGhiJkl/edit#slide=id.p"); }) === "missing_token", "missing token for Slides URL");
        assert(failure(() => { getPage("1abcDefGhiJkl", "p"); }) === "missing_token", "missing token for getPage");
        assert(failure(() => { getThumbnail("1abcDefGhiJkl", "p"); }) === "missing_token", "missing token for getThumbnail");
        assert(failure(() => { extractText("1abcDefGhiJkl"); }) === "missing_token", "missing token for extractText");
    }
}
