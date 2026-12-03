// Exercise `@submilli/google-slides` against a mocked Submilli host and mocked
// Google Slides API v1 server, without network access or credentials.
//
//   node --test packages/google-slides/scripts/contract.test.mjs
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { stripTypeScriptTypes } from 'node:module';
import { test } from 'node:test';

const API = 'https://slides.googleapis.com/v1/';
const TOKEN = 'test-google-token';

let requests = [];
let checks = [];
let routes = [];
let denied = () => false;
let tokenValue = TOKEN;

function reset() {
    requests = [];
    checks = [];
    routes = [];
    denied = () => false;
    tokenValue = TOKEN;
}

function on(method, pattern, answer) {
    routes.push({ method, pattern, answer });
}

function reply(status, data) {
    return { status, data };
}

function respond(method, url, body, headers) {
    const path = url.startsWith(API) ? url.slice(API.length) : url;
    const sent = { method, url, path, body, headers };
    requests.push(sent);
    for (const route of routes) {
        if (route.method !== method) continue;
        const matched = typeof route.pattern === 'string' ? path === route.pattern : route.pattern.test(path);
        if (!matched) continue;
        const answer = typeof route.answer === 'function' ? route.answer(sent) : route.answer;
        const text = typeof answer.data === 'string' ? answer.data : answer.data === undefined ? '' : JSON.stringify(answer.data);
        const status = answer.status ?? 200;
        return {
            status,
            ok: status >= 200 && status < 300,
            statusText: status === 404 ? 'Not Found' : 'OK',
            body: text,
            headers: { get: () => null },
        };
    }
    return {
        status: 404,
        ok: false,
        statusText: 'Not Found',
        body: JSON.stringify({ error: { code: 404, status: 'NOT_FOUND', message: 'No route for ' + method + ' ' + path } }),
        headers: { get: () => null },
    };
}

function asObject(headers) {
    return headers instanceof Map ? Object.fromEntries(headers) : headers;
}

function parseUrl(raw) {
    const u = new URL(raw);
    return {
        protocol: u.protocol.replace(/:$/, ''),
        host: u.hostname,
        port: u.port ? Number(u.port) : undefined,
        path: u.pathname,
    };
}

const host = {
    get: (url, headers) => respond('GET', url, null, asObject(headers)),
    post: (url, body, headers) => respond('POST', url, JSON.parse(JSON.stringify(body)), asObject(headers)),
    check: (capability, context) => {
        checks.push({ capability, context });
        if (denied(capability, context)) throw new Error('Permission denied: ' + capability);
    },
    encodeComponent: encodeURIComponent,
    encodeQuery: (map) => new URLSearchParams(map instanceof Map ? [...map.entries()] : Object.entries(map)).toString(),
    parse: parseUrl,
    secrets: { get: (name) => (name === 'GOOGLE_ACCESS_TOKEN' ? tokenValue : undefined) },
};

async function loadPackage() {
    const modules = ['errors', 'types', 'helpers', 'parse', 'request', 'lib'];
    const sources = await Promise.all(
        modules.map((name) => readFile(new URL(`../src/${name}.ts`, import.meta.url), 'utf8')),
    );
    const merged = sources
        .map((src) =>
            src
                .replace(/^import\s+[\s\S]*?from "submilli:[^"]+";\n/gm, '')
                .replace(/^import\s+[\s\S]*?from "\.\/[^"]+";\n/gm, '')
                .replace(/^export\s+(?:type\s+)?\{[\s\S]*?\}\s+from "\.\/[^"]+";\n/gm, ''),
        )
        .join('\n');
    globalThis.__googleSlidesHost = host;
    const prelude =
        'const { get, post, check, encodeComponent, encodeQuery, parse, secrets } = globalThis.__googleSlidesHost;\n';
    return import(
        `data:text/javascript;base64,${Buffer.from(prelude + stripTypeScriptTypes(merged)).toString('base64')}`
    );
}

const slides = await loadPackage();

const SAMPLE_PRESENTATION = {
    presentationId: 'deck1',
    title: 'Customer Pitch',
    revisionId: 'rev-10',
    locale: 'en',
    pageSize: {
        width: { magnitude: 9144000, unit: 'EMU' },
        height: { magnitude: 5143500, unit: 'EMU' },
    },
    slides: [
        {
            objectId: 'slide_1',
            pageType: 'SLIDE',
            pageElements: [
                {
                    objectId: 'title_shape',
                    size: { width: { magnitude: 600, unit: 'PT' }, height: { magnitude: 80, unit: 'PT' } },
                    transform: { scaleX: 1, scaleY: 1, translateX: 127000, translateY: 254000, unit: 'EMU' },
                    shape: {
                        shapeType: 'TEXT_BOX',
                        placeholder: { type: 'TITLE', index: 0 },
                        text: {
                            textElements: [
                                { startIndex: 0, endIndex: 1, paragraphMarker: {} },
                                {
                                    startIndex: 0,
                                    endIndex: 13,
                                    textRun: {
                                        content: 'Hello {{co}}\n',
                                        style: {
                                            bold: true,
                                            fontSize: { magnitude: 24, unit: 'PT' },
                                            foregroundColor: { opaqueColor: { rgbColor: {} } },
                                            link: { url: 'https://submilli.ai' },
                                        },
                                    },
                                },
                            ],
                        },
                    },
                },
                {
                    objectId: 'tbl_1',
                    table: {
                        rows: 2,
                        columns: 2,
                        tableRows: [
                            {
                                rowHeight: { unit: 'PT' },
                                tableCells: [
                                    { location: { rowIndex: 0, columnIndex: 0 }, text: { textElements: [{ startIndex: 0, endIndex: 5, textRun: { content: 'Plan\n' } }] } },
                                    { location: { rowIndex: 0, columnIndex: 1 }, text: { textElements: [{ startIndex: 0, endIndex: 6, textRun: { content: 'Price\n' } }] } },
                                ],
                            },
                            {
                                tableCells: [
                                    { location: { rowIndex: 1, columnIndex: 0 }, text: { textElements: [{ startIndex: 0, endIndex: 4, textRun: { content: 'Pro\n' } }] } },
                                    { location: { rowIndex: 1, columnIndex: 1 }, text: { textElements: [{ startIndex: 0, endIndex: 5, textRun: { content: '$100\n' } }] } },
                                ],
                            },
                        ],
                    },
                },
                {
                    objectId: 'grp_1',
                    elementGroup: {
                        children: [
                            {
                                objectId: 'img_1',
                                title: 'Logo',
                                image: { contentUrl: 'https://example.com/logo.png' },
                            },
                            {
                                objectId: 'wa_1',
                                wordArt: { renderedText: 'Submilli' },
                            },
                        ],
                    },
                },
            ],
            slideProperties: {
                layoutObjectId: 'layout_1',
                masterObjectId: 'master_1',
                isSkipped: false,
                notesPage: {
                    objectId: 'notes_p1',
                    pageType: 'NOTES',
                    notesProperties: { speakerNotesObjectId: 'notes_s1' },
                    pageElements: [
                        {
                            objectId: 'notes_s1',
                            shape: {
                                shapeType: 'TEXT_BOX',
                                placeholder: { type: 'BODY' },
                                text: {
                                    textElements: [
                                        { startIndex: 0, endIndex: 17, textRun: { content: 'Talk about ROI.\n' } },
                                    ],
                                },
                            },
                        },
                    ],
                },
            },
        },
    ],
    masters: [{ objectId: 'master_1', pageType: 'MASTER', masterProperties: { displayName: 'Default' }, pageElements: [] }],
    layouts: [{ objectId: 'layout_1', pageType: 'LAYOUT', layoutProperties: { name: 'TITLE', displayName: 'Title Slide' }, pageElements: [] }],
};

test('getPresentation normalizes URL, EMU/PT dimensions, proto3 zero channels, shapes, tables, groups, and speaker notes', () => {
    reset();
    on('GET', 'presentations/deck1', reply(200, SAMPLE_PRESENTATION));

    const deck = slides.getPresentation('https://docs.google.com/presentation/d/deck1/edit#slide=id.slide_1');
    assert.equal(checks.length, 1);
    assert.equal(checks[0].capability, 'submilli/google-slides.getPresentation');
    assert.deepEqual(checks[0].context, { presentationId: 'deck1' });
    assert.equal(requests[0].headers.Authorization, 'Bearer ' + TOKEN);

    assert.equal(deck.presentationId, 'deck1');
    assert.equal(deck.title, 'Customer Pitch');
    assert.equal(deck.revisionId, 'rev-10');
    assert.equal(deck.pageSize.widthPt, 720);
    assert.equal(deck.pageSize.heightPt, 405);

    const s1 = deck.slides[0];
    assert.equal(s1.objectId, 'slide_1');
    assert.equal(s1.pageElements[0].transform.translateXPt, 10);
    assert.equal(s1.pageElements[0].transform.translateYPt, 20);
    assert.equal(s1.pageElements[0].content.shape.plainText, 'Hello {{co}}');
    const run = s1.pageElements[0].content.shape.text.textElements[1].content;
    assert.equal(run.style.foregroundColor, '#000000');
    assert.equal(run.style.fontSizePt, 24);
    assert.equal(run.style.link.url, 'https://submilli.ai');

    // Proto3 0pt rowHeight `{ unit: "PT" }` -> 0
    assert.equal(s1.pageElements[1].content.table.tableRows[0].rowHeightPt, 0);
    assert.equal(s1.pageElements[1].content.table.tableRows[1].tableCells[1].plainText, '$100');
    assert.equal(s1.pageElements[2].content.kind, 'elementGroup');
    assert.equal(s1.pageElements[2].content.children[0].content.image.contentUrl, 'https://example.com/logo.png');
    assert.equal(s1.slideProperties.notesPage.notesProperties.speakerNotesObjectId, 'notes_s1');
    assert.equal(slides.getSpeakerNotes(s1).text, 'Talk about ROI.');
});

test('getPage, getThumbnail, and extractText construct exact REST paths, query params, and semantic checks', () => {
    reset();
    on('GET', 'presentations/deck1/pages/slide_1', reply(200, SAMPLE_PRESENTATION.slides[0]));
    on('GET', 'presentations/deck1/pages/slide_1/thumbnail?thumbnailProperties.mimeType=PNG&thumbnailProperties.thumbnailSize=LARGE', reply(200, {
        contentUrl: 'https://lh3.googleusercontent.com/thumb.png',
        width: 1600,
        height: 900,
    }));
    on('GET', 'presentations/deck1', reply(200, SAMPLE_PRESENTATION));

    const page = slides.getPage('deck1', 'slide_1');
    assert.equal(page.objectId, 'slide_1');
    assert.deepEqual(checks[0], {
        capability: 'submilli/google-slides.getPage',
        context: { presentationId: 'deck1', pageObjectId: 'slide_1' },
    });

    const thumb = slides.getThumbnail('deck1', 'slide_1', { mimeType: 'PNG', thumbnailSize: 'LARGE' });
    assert.equal(thumb.contentUrl, 'https://lh3.googleusercontent.com/thumb.png');
    assert.equal(thumb.width, 1600);
    assert.equal(thumb.height, 900);
    assert.deepEqual(checks[1], {
        capability: 'submilli/google-slides.getThumbnail',
        context: { presentationId: 'deck1', pageObjectId: 'slide_1' },
    });

    const extracted = slides.extractText('https://docs.google.com/presentation/u/1/d/deck1/edit');
    assert.equal(extracted.slides.length, 1);
    assert.equal(extracted.slides[0].title, 'Hello {{co}}');
    assert.equal(extracted.slides[0].speakerNotes, 'Talk about ROI.');
    assert.deepEqual(extracted.slides[0].tables[0], [['Plan', 'Price'], ['Pro', '$100']]);
    assert.deepEqual(checks[2], {
        capability: 'submilli/google-slides.extractText',
        context: { presentationId: 'deck1' },
    });

    // 404 returns null for all reads
    assert.equal(slides.getPresentation('missing'), null);
    assert.equal(slides.getPage('deck1', 'missing_slide'), null);
    assert.equal(slides.getThumbnail('deck1', 'missing_slide'), null);
    assert.equal(slides.extractText('missing'), null);
});

test('createPresentation and replaceAllText send exact payloads and aggregate occurrence counts', () => {
    reset();
    on('POST', 'presentations', reply(200, {
        presentationId: 'new-deck',
        title: 'Tailored Deck',
        revisionId: 'r0',
        slides: [{ objectId: 'p', pageType: 'SLIDE', pageElements: [] }],
    }));

    const created = slides.createPresentation('Tailored Deck', {
        pageSize: { widthPt: 720, heightPt: 405 },
        locale: 'en',
    });
    assert.equal(created.presentationId, 'new-deck');
    assert.deepEqual(checks[0], { capability: 'submilli/google-slides.createPresentation', context: {} });
    assert.deepEqual(requests[0].body, {
        title: 'Tailored Deck',
        pageSize: {
            width: { magnitude: 720, unit: 'PT' },
            height: { magnitude: 405, unit: 'PT' },
        },
        locale: 'en',
    });

    on('POST', 'presentations/new-deck:batchUpdate', reply(200, {
        presentationId: 'new-deck',
        writeControl: { requiredRevisionId: 'r1' },
        replies: [
            { replaceAllText: { occurrencesChanged: 3 } },
            { replaceAllText: {} },
        ],
    }));

    const rep = slides.replaceAllText('new-deck', [
        { find: '{{co}}', replace: 'Acme' },
        { find: '{{unused}}', replace: 'x', matchCase: false, pageObjectIds: ['slide_2'] },
    ], { pageObjectIds: ['slide_1'], requiredRevisionId: 'r0' });

    assert.deepEqual(checks[1], {
        capability: 'submilli/google-slides.replaceAllText',
        context: { presentationId: 'new-deck', replacementCount: 2 },
    });
    assert.equal(rep.revisionId, 'r1');
    assert.equal(rep.totalOccurrencesChanged, 3);
    assert.deepEqual(rep.occurrencesByRule, [3, 0]);
    assert.deepEqual(requests[1].body, {
        requests: [
            { replaceAllText: { containsText: { text: '{{co}}', matchCase: true }, replaceText: 'Acme', pageObjectIds: ['slide_1'] } },
            { replaceAllText: { containsText: { text: '{{unused}}', matchCase: false }, replaceText: 'x', pageObjectIds: ['slide_2'] } },
        ],
        writeControl: { requiredRevisionId: 'r0' },
    });
});

test('updateSpeakerNotes handles non-empty, empty-initial, clear-to-empty, and no-op empty notes safely', () => {
    reset();
    // Case 1: non-empty existing notes -> deleteText(ALL) + insertText(0)
    on('GET', 'presentations/deck1/pages/slide_nonempty', reply(200, {
        objectId: 'slide_nonempty',
        pageType: 'SLIDE',
        slideProperties: {
            notesPage: {
                objectId: 'np1',
                notesProperties: { speakerNotesObjectId: 'notes_1' },
                pageElements: [{
                    objectId: 'notes_1',
                    shape: { text: { textElements: [{ startIndex: 0, endIndex: 10, textRun: { content: 'Old note\n' } }] } },
                }],
            },
        },
    }));
    // Case 2: empty existing notes (only trailing \n) -> skips deleteText to avoid HTTP 400!
    on('GET', 'presentations/deck1/pages/slide_empty', reply(200, {
        objectId: 'slide_empty',
        pageType: 'SLIDE',
        slideProperties: {
            notesPage: {
                objectId: 'np2',
                notesProperties: { speakerNotesObjectId: 'notes_2' },
                pageElements: [{
                    objectId: 'notes_2',
                    shape: { text: { textElements: [{ startIndex: 0, endIndex: 1, textRun: { content: '\n' } }] } },
                }],
            },
        },
    }));
    // Case 3: missing speakerNotesObjectId
    on('GET', 'presentations/deck1/pages/slide_no_notes', reply(200, {
        objectId: 'slide_no_notes',
        pageType: 'SLIDE',
        slideProperties: {},
    }));
    on('POST', 'presentations/deck1:batchUpdate', reply(200, {
        presentationId: 'deck1',
        writeControl: { requiredRevisionId: 'rev-updated' },
        replies: [{}, {}],
    }));

    const r1 = slides.updateSpeakerNotes('deck1', 'slide_nonempty', 'New talking points', { requiredRevisionId: 'rev-1' });
    assert.equal(r1.speakerNotesObjectId, 'notes_1');
    assert.equal(r1.revisionId, 'rev-updated');
    assert.deepEqual(checks[0], {
        capability: 'submilli/google-slides.updateSpeakerNotes',
        context: { presentationId: 'deck1', slideObjectId: 'slide_nonempty' },
    });
    const post1 = requests.find((r) => r.method === 'POST');
    assert.deepEqual(post1.body, {
        requests: [
            { deleteText: { objectId: 'notes_1', textRange: { type: 'ALL' } } },
            { insertText: { objectId: 'notes_1', insertionIndex: 0, text: 'New talking points' } },
        ],
        writeControl: { requiredRevisionId: 'rev-1' },
    });

    // Empty initial notes -> only insertText
    requests = [];
    const r2 = slides.updateSpeakerNotes('deck1', 'slide_empty', 'Fresh notes');
    assert.equal(r2.speakerNotesObjectId, 'notes_2');
    const post2 = requests.find((r) => r.method === 'POST');
    assert.deepEqual(post2.body, {
        requests: [
            { insertText: { objectId: 'notes_2', insertionIndex: 0, text: 'Fresh notes' } },
        ],
    });

    // Clearing non-empty notes to "" -> only deleteText
    requests = [];
    slides.updateSpeakerNotes('deck1', 'slide_nonempty', '');
    const post3 = requests.find((r) => r.method === 'POST');
    assert.deepEqual(post3.body, {
        requests: [
            { deleteText: { objectId: 'notes_1', textRange: { type: 'ALL' } } },
        ],
    });

    // Clearing already-empty notes to "" without requiredRevisionId -> no POST sent
    requests = [];
    const r4 = slides.updateSpeakerNotes('deck1', 'slide_empty', '');
    assert.equal(r4.speakerNotesObjectId, 'notes_2');
    assert.equal(requests.filter((r) => r.method === 'POST').length, 0);

    // Clearing already-empty notes WITH requiredRevisionId enforces optimistic concurrency
    on('GET', 'presentations/deck1', reply(200, { presentationId: 'deck1', title: 'Deck', revisionId: 'rev-current', slides: [] }));
    assert.throws(
        () => slides.updateSpeakerNotes('deck1', 'slide_empty', '', { requiredRevisionId: 'rev-stale' }),
        (e) => e.code === 'FAILED_PRECONDITION' && e.status === 412,
    );
    const r5 = slides.updateSpeakerNotes('deck1', 'slide_empty', '', { requiredRevisionId: 'rev-current' });
    assert.equal(r5.revisionId, 'rev-current');

    // Missing slide -> 404 SlidesError; missing speakerNotesObjectId -> speaker_notes_not_found
    assert.throws(() => slides.updateSpeakerNotes('deck1', 'missing_slide', 'hi'), (e) => e.code === 'not_found' && e.status === 404);
    assert.throws(() => slides.updateSpeakerNotes('deck1', 'slide_no_notes', 'hi'), (e) => e.code === 'speaker_notes_not_found');
});

test('duplicateSlide and deleteSlide verify target is a SLIDE, enforce checks, and decode responses', () => {
    reset();
    on('GET', 'presentations/deck1/pages/slide_1', reply(200, { objectId: 'slide_1', pageType: 'SLIDE', pageElements: [] }));
    on('GET', 'presentations/deck1/pages/slide_copy_1', reply(200, { objectId: 'slide_copy_1', pageType: 'SLIDE', pageElements: [] }));
    on('GET', 'presentations/deck1/pages/layout_1', reply(200, { objectId: 'layout_1', pageType: 'LAYOUT', pageElements: [] }));
    on('POST', 'presentations/deck1:batchUpdate', (sent) => {
        if (sent.body.requests[0].duplicateObject) {
            return reply(200, {
                presentationId: 'deck1',
                writeControl: { requiredRevisionId: 'r-dup' },
                replies: [{ duplicateObject: { objectId: 'slide_copy_1' } }],
            });
        }
        return reply(200, {
            presentationId: 'deck1',
            writeControl: { requiredRevisionId: 'r-del' },
            replies: [{}],
        });
    });

    const dup = slides.duplicateSlide('deck1', 'slide_1', {
        objectIds: [{ sourceObjectId: 'slide_1', copyObjectId: 'slide_copy_1' }],
        requiredRevisionId: 'r-0',
    });
    assert.equal(dup.newSlideObjectId, 'slide_copy_1');
    assert.equal(dup.revisionId, 'r-dup');
    assert.deepEqual(checks[0], {
        capability: 'submilli/google-slides.duplicateSlide',
        context: { presentationId: 'deck1', slideObjectId: 'slide_1' },
    });
    const postDup = requests.find((r) => r.method === 'POST');
    assert.deepEqual(postDup.body, {
        requests: [{ duplicateObject: { objectId: 'slide_1', objectIds: { slide_1: 'slide_copy_1' } } }],
        writeControl: { requiredRevisionId: 'r-0' },
    });

    requests = [];
    const del = slides.deleteSlide('deck1', 'slide_copy_1');
    assert.equal(del.deletedSlideObjectId, 'slide_copy_1');
    assert.equal(del.revisionId, 'r-del');
    assert.deepEqual(checks[1], {
        capability: 'submilli/google-slides.deleteSlide',
        context: { presentationId: 'deck1', slideObjectId: 'slide_copy_1' },
    });
    const postDel = requests.find((r) => r.method === 'POST');
    assert.deepEqual(postDel.body, {
        requests: [{ deleteObject: { objectId: 'slide_copy_1' } }],
    });

    // Reject missing slide (404) and non-slide page (LAYOUT) without sending POST
    requests = [];
    assert.throws(() => slides.duplicateSlide('deck1', 'missing_slide'), (e) => e.code === 'not_found' && e.status === 404);
    assert.throws(() => slides.duplicateSlide('deck1', 'layout_1'), (e) => e.code === 'not_a_slide' && e.status === 0);
    assert.throws(() => slides.deleteSlide('deck1', 'missing_slide'), (e) => e.code === 'not_found' && e.status === 404);
    assert.throws(() => slides.deleteSlide('deck1', 'layout_1'), (e) => e.code === 'not_a_slide' && e.status === 0);
    assert.equal(requests.filter((r) => r.method === 'POST').length, 0);
});

test('batchUpdate encodes all SlideUpdate variants, auto field masks, null clearing, requestTypes, and imageHosts', () => {
    reset();
    const updates = [
        { kind: 'createSlide', objectId: 's_new', insertionIndex: 1, predefinedLayout: 'TITLE_AND_BODY' },
        { kind: 'createShape', objectId: 'box_1', shapeType: 'TEXT_BOX', pageObjectId: 's_new', size: { widthPt: 300, heightPt: 60 }, transform: { xPt: 20, yPt: 40 } },
        { kind: 'insertText', objectId: 'box_1', insertionIndex: 0, text: 'Hello' },
        { kind: 'updateTextStyle', objectId: 'box_1', textRange: { type: 'FIXED_RANGE', startIndex: 0, endIndex: 5 }, style: { bold: true, fontSizePt: 18, foregroundColor: '#1a73e8', link: null } },
        { kind: 'createParagraphBullets', objectId: 'box_1', bulletPreset: 'BULLET_CHECKBOX', textRange: { type: 'ALL' } },
        { kind: 'deleteParagraphBullets', objectId: 'box_1', textRange: { type: 'ALL' } },
        { kind: 'deleteText', objectId: 'box_1', textRange: { type: 'FROM_START_INDEX', startIndex: 2 } },
        { kind: 'createImage', pageObjectId: 's_new', url: 'https://Example.COM/a.png', size: { widthPt: 100, heightPt: 100 } },
        { kind: 'replaceAllShapesWithImage', imageUrl: 'https://CDN.Example.org/b.png', containsText: '{{logo}}', imageReplaceMethod: 'CENTER_INSIDE' },
        { kind: 'replaceImage', imageObjectId: 'img_1', url: 'https://example.com/c.png', imageReplaceMethod: 'CENTER_CROP' },
        { kind: 'createTable', objectId: 'tbl_new', pageObjectId: 's_new', rows: 2, columns: 3 },
        { kind: 'insertTableRows', tableObjectId: 'tbl_new', cellLocation: { rowIndex: 0, columnIndex: 0 }, insertBelow: true, number: 2 },
        { kind: 'insertTableColumns', tableObjectId: 'tbl_new', cellLocation: { rowIndex: 0, columnIndex: 0 }, insertRight: false, number: 1 },
        { kind: 'deleteTableRow', tableObjectId: 'tbl_new', cellLocation: { rowIndex: 1, columnIndex: 0 } },
        { kind: 'deleteTableColumn', tableObjectId: 'tbl_new', cellLocation: { rowIndex: 0, columnIndex: 1 } },
        { kind: 'updatePageElementAltText', objectId: 'img_1', title: 'Logo', description: 'Company mark' },
        { kind: 'updateSlideProperties', objectId: 's_new', isSkipped: true },
        { kind: 'updateSlidesPosition', slideObjectIds: ['s_new'], insertionIndex: 0 },
        { kind: 'duplicateObject', objectId: 's_new' },
    ];
    on('POST', 'presentations/deck1:batchUpdate', reply(200, {
        presentationId: 'deck1',
        writeControl: { requiredRevisionId: 'r-all' },
        replies: [
            { createSlide: { objectId: 's_new' } },
            { createShape: { objectId: 'box_1' } },
            {}, {}, {}, {}, {},
            { createImage: { objectId: 'img_new' } },
            { replaceAllShapesWithImage: { occurrencesChanged: 2 } },
            {},
            { createTable: { objectId: 'tbl_new' } },
            {}, {}, {}, {}, {}, {}, {},
            { duplicateObject: { objectId: 's_dup' } },
        ],
    }));

    const res = slides.batchUpdate('deck1', updates, { requiredRevisionId: 'r-prev' });
    assert.equal(res.revisionId, 'r-all');
    assert.equal(res.replies.length, updates.length);
    assert.equal(res.replies[0].kind, 'createSlide');
    assert.equal(res.replies[8].kind, 'replaceAllShapesWithImage');
    assert.equal(res.replies[8].occurrencesChanged, 2);

    assert.equal(checks[0].capability, 'submilli/google-slides.batchUpdate');
    assert.equal(checks[0].context.presentationId, 'deck1');
    assert.equal(checks[0].context.requestCount, updates.length);
    assert.deepEqual(checks[0].context.imageHosts, ['cdn.example.org', 'example.com']);
    assert.ok(checks[0].context.requestTypes.includes('updateTextStyle'));

    const sent = requests[0].body.requests;
    assert.equal(sent[3].updateTextStyle.fields, 'bold,fontSize,foregroundColor,link');
    assert.equal('link' in sent[3].updateTextStyle.style, false, 'null link omitted from body while present in fields mask');
    assert.equal(sent[16].updateSlideProperties.fields, 'isSkipped');

    // Non-image batchUpdate emits empty imageHosts: []
    reset();
    on('POST', 'presentations/deck1:batchUpdate', reply(200, {
        presentationId: 'deck1',
        writeControl: { requiredRevisionId: 'r-text' },
        replies: [{}],
    }));
    slides.batchUpdate('deck1', [{ kind: 'updateSlideProperties', objectId: 's_new', isSkipped: false }]);
    assert.deepEqual(checks[0].context.imageHosts, []);
});

test('error decoding and permission denials stop before HTTP calls', () => {
    reset();
    denied = (cap, ctx) => cap === 'submilli/google-slides.getPresentation' && ctx.presentationId === 'secretDeck';
    assert.throws(() => slides.getPresentation('secretDeck'), /Permission denied/);
    assert.equal(requests.length, 0);

    reset();
    on('GET', 'presentations/err1', reply(403, '\n  {"error":{"status":"PERMISSION_DENIED","message":"Denied","errors":[{"reason":""}]}}'));
    assert.throws(() => slides.getPresentation('err1'), (e) => e.code === 'PERMISSION_DENIED' && e.status === 403);

    on('GET', 'presentations/err2', reply(401, '{"error":"invalid_token","error_description":"Token expired"}'));
    assert.throws(() => slides.getPresentation('err2'), (e) => e.code === 'invalid_token' && e.status === 401);

    on('GET', 'presentations/err3', reply(502, '<html>Bad Gateway</html>'));
    assert.throws(() => slides.getPresentation('err3'), (e) => e.code === 'http_error' && e.status === 502);

    on('GET', 'presentations/err4', reply(200, 'not-json'));
    assert.throws(() => slides.getPresentation('err4'), (e) => e.code === 'invalid_response' && e.status === 200);

    on('GET', 'presentations/err5', reply(200, 'null'));
    assert.throws(() => slides.getPresentation('err5'), (e) => e.code === 'invalid_response' && e.status === 200);

    on('GET', 'presentations/err6', reply(200, '[]'));
    assert.throws(() => slides.getPresentation('err6'), (e) => e.code === 'invalid_response' && e.status === 200);

    on('GET', 'presentations/err7', reply(401, 'Unauthorized'));
    assert.throws(() => slides.getPresentation('err7'), (e) => e.code === 'unauthorized' && e.status === 401);

    // Proto3 90-degree rotated transform omits zero scaleX/scaleY; non-numeric magnitude ignored; WIDTH2000_PX supported
    on('GET', 'presentations/rot1', reply(200, {
        presentationId: 'rot1',
        title: 'Rotated',
        revisionId: 'r1',
        slides: [{
            objectId: 's1',
            pageType: 'SLIDE',
            pageElements: [{
                objectId: 'el_rot',
                size: { width: { magnitude: 'bad', unit: 'PT' }, height: { magnitude: 50, unit: 'PT' } },
                transform: { shearX: -1, shearY: 1, translateX: 127000, translateY: 254000, unit: 'EMU' },
                video: { source: 'YOUTUBE', id: 'vid1', url: 'https://youtube.com/watch?v=vid1' },
            }],
        }],
    }));
    const rot = slides.getPresentation('rot1');
    assert.equal(rot.slides[0].pageElements[0].transform.scaleX, 0);
    assert.equal(rot.slides[0].pageElements[0].transform.scaleY, 0);
    assert.equal(rot.slides[0].pageElements[0].size.widthPt, undefined);
    assert.equal(rot.slides[0].pageElements[0].size.heightPt, 50);
    assert.equal(rot.slides[0].pageElements[0].content.kind, 'video');

    on('GET', 'presentations/rot1/pages/s1/thumbnail?thumbnailProperties.thumbnailSize=WIDTH2000_PX', reply(200, {
        contentUrl: 'https://lh3.googleusercontent.com/w2000.png',
        width: 2000,
        height: 1125,
    }));
    const w2k = slides.getThumbnail('rot1', 's1', { thumbnailSize: 'WIDTH2000_PX' });
    assert.equal(w2k.width, 2000);

    tokenValue = undefined;
    assert.throws(() => slides.getPresentation('deck1'), (e) => e.code === 'missing_token' && e.status === 0);
});
