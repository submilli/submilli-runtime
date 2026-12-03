# Google Slides

Use `@submilli/google-slides` to read, create, and tailor Google Slides
presentations with typed slides, shapes, tables, speaker notes, and batch
updates.

<!-- submilli:if capability="submilli/google-slides.getPresentation" -->
- read full typed presentations (metadata, slides, shapes, tables, speaker notes IDs) with `getPresentation`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.getPage" -->
- fetch a single slide, master, or layout page with `getPage`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.getThumbnail" -->
- fetch a rendered slide thumbnail URL and size with `getThumbnail`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.extractText" -->
- fetch and extract structured per-slide text, tables, and speaker notes with `extractText`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.createPresentation" -->
- create a new presentation with `createPresentation`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.replaceAllText" -->
- fill template placeholders across a presentation or selected slides with `replaceAllText`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.updateSpeakerNotes" -->
- replace speaker notes on a specific slide with `updateSpeakerNotes`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.duplicateSlide" -->
- duplicate a slide with `duplicateSlide`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.deleteSlide" -->
- delete a slide with `deleteSlide`
<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.batchUpdate" -->
- run atomic typed `SlideUpdate` mutations with `batchUpdate`
<!-- submilli:endif -->

Every presentation-scoped operation accepts either a raw `presentationId` (same
as Google Drive `file.id` from `@submilli/google-drive`) or a
`docs.google.com/presentation/d/<id>/...` URL. Dimensions use plain numbers in
points (`*Pt`), and colors accept CSS hex strings such as `"#1a73e8"` (or `null`
in style patches to clear). Copying presentations, sharing, and file-level
comments belong in `@submilli/google-drive`.

<!-- submilli:if any="submilli/google-slides.getPresentation submilli/google-slides.getPage submilli/google-slides.getThumbnail submilli/google-slides.extractText" -->

`getPresentation`, `getPage`, `getThumbnail`, and `extractText` return `null` on
HTTP 404 (when the presentation or page does not exist) instead of throwing.

<!-- submilli:endif -->

<!-- submilli:if any="submilli/google-slides.getPresentation submilli/google-slides.createPresentation" -->

Use the pure in-memory helpers on any `Presentation`:
- `extractPresentationText(presentation)` for structured per-slide text, tables, and speaker notes
- `toMarkdown(presentation)` for a readable Markdown summary of the deck
- `getSlide(presentation, indexOrObjectId)` to select a slide by zero-based index or `objectId`
- `findText(presentation, query)` to locate exact UTF-16 text spans inside shapes, tables, or speaker notes

<!-- submilli:endif -->
<!-- submilli:if any="submilli/google-slides.getPresentation submilli/google-slides.createPresentation submilli/google-slides.getPage" -->

Use `getSpeakerNotes(slide)` on any slide `Page` to read its `speakerNotesObjectId` and speaker notes text.

<!-- submilli:endif -->

<!-- submilli:if capability="submilli/google-slides.batchUpdate" -->

In `batchUpdate`, style patches derive Google's `fields` mask automatically from
the properties you supply. Image updates (`createImage`, `replaceImage`,
`replaceAllShapesWithImage`) check their normalized target hosts via
`imageHosts`. Pass `requiredRevisionId: presentation.revisionId` for optimistic
concurrency control.

<!-- submilli:endif -->

Credentials are supplied internally; never request, accept, or pass an access
token in package calls. API and validation failures throw `SlidesError`. A
`PermissionDeniedError` means the operation is forbidden by policy rather than
mis-called; do not retry a denied call with different arguments unless you have
a permitted target.

<!-- submilli:if any="submilli/google-slides.createPresentation submilli/google-slides.replaceAllText submilli/google-slides.updateSpeakerNotes submilli/google-slides.duplicateSlide submilli/google-slides.deleteSlide submilli/google-slides.batchUpdate" -->

Do not blindly retry mutations when the outcome is uncertain.

<!-- submilli:endif -->

<!-- submilli:if capability="submilli/google-slides.getPresentation" -->

## Example: Read a presentation as Markdown

Fetch a presentation from its URL and render its slides and speaker notes.

```ts
import slides from "@submilli/google-slides";

function main(): string {
    const deck = slides.getPresentation("https://docs.google.com/presentation/d/1abcDefGhiJkl/edit");
    if (deck === null) return "Presentation not found";
    return slides.toMarkdown(deck);
}
```

<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.replaceAllText" -->

## Example: Fill template placeholders

Replace placeholder tokens across a copied template deck in one atomic batch.

```ts
import slides from "@submilli/google-slides";

function main(): string {
    const res = slides.replaceAllText("1abcDefGhiJkl", [
        { find: "{{customer}}", replace: "Acme Corp" },
        { find: "{{quarter}}", replace: "Q4 2026" },
    ]);
    return "Updated " + res.totalOccurrencesChanged.toString() + " placeholders";
}
```

<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.updateSpeakerNotes" -->

## Example: Update speaker notes

Write presenter talking points on a slide without manual text-range math.

```ts
import slides from "@submilli/google-slides";

function main(): string {
    const res = slides.updateSpeakerNotes(
        "1abcDefGhiJkl",
        "g12345_0_0",
        "Highlight latency benchmarks and semantic permission guarantees.",
    );
    return res.speakerNotesObjectId;
}
```

<!-- submilli:endif -->
<!-- submilli:if capability="submilli/google-slides.batchUpdate" -->

## Example: Typed batchUpdate

Style a shape's text and skip a backup slide in one atomic request.

```ts
import slides from "@submilli/google-slides";

function main(): string {
    const res = slides.batchUpdate("1abcDefGhiJkl", [
        {
            kind: "updateTextStyle",
            objectId: "shape_title_1",
            textRange: { type: "ALL" },
            style: { bold: true, foregroundColor: "#1a73e8", link: null },
        },
        {
            kind: "updateSlideProperties",
            objectId: "slide_appendix_1",
            isSkipped: true,
        },
    ]);
    return res.revisionId;
}
```

<!-- submilli:endif -->
