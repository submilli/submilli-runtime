// Exercise `@submilli/google-docs` against a mocked Submilli host and mocked
// Google Docs API v1 server, without network access or credentials.
//
//   node --test packages/google-docs/scripts/contract.test.mjs
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { stripTypeScriptTypes } from 'node:module';
import { test } from 'node:test';

const API = 'https://docs.googleapis.com/v1/';
const TOKEN = 'test-google-token';

let requests = [];
let checks = [];
let routes = [];
let denied = () => false;

function reset() {
    requests = [];
    checks = [];
    routes = [];
    denied = () => false;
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
    secrets: { get: (name) => (name === 'GOOGLE_ACCESS_TOKEN' ? TOKEN : undefined) },
};

async function loadPackage() {
    const modules = ['errors', 'types', 'helpers', 'parse', 'request', 'blocks', 'lib'];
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
    globalThis.__googleDocsHost = host;
    const prelude =
        'const { get, post, check, encodeComponent, encodeQuery, parse, secrets } = globalThis.__googleDocsHost;\n';
    return import(
        `data:text/javascript;base64,${Buffer.from(prelude + stripTypeScriptTypes(merged)).toString('base64')}`
    );
}

const docs = await loadPackage();

test('getDocument parses all 11 ParagraphElement kinds, 4 StructuralElement kinds, tabs, and styles', () => {
    reset();
    on('GET', 'documents/doc1?includeTabsContent=true', reply(200, {
        documentId: 'doc1',
        title: 'Rich Doc',
        revisionId: 'rev-42',
        suggestionsViewMode: 'SUGGESTIONS_INLINE',
        tabs: [
            {
                tabProperties: { tabId: 't.0', title: 'Main', index: 0, nestingLevel: 0, iconEmoji: '📄' },
                documentTab: {
                    body: {
                        content: [
                            { startIndex: 0, endIndex: 1, sectionBreak: { sectionStyle: { marginTop: { magnitude: 72, unit: 'PT' }, sectionType: 'NEXT_PAGE' } } },
                            {
                                startIndex: 1,
                                endIndex: 30,
                                paragraph: {
                                    paragraphStyle: {
                                        namedStyleType: 'HEADING_1',
                                        alignment: 'CENTER',
                                        spaceAbove: { magnitude: 12, unit: 'PT' },
                                        shading: { backgroundColor: { color: { rgbColor: { red: 1, green: 1 } } } },
                                    },
                                    elements: [
                                        { startIndex: 1, endIndex: 6, textRun: { content: 'Hello', textStyle: { bold: true, foregroundColor: { color: { rgbColor: {} } }, fontSize: { magnitude: 14, unit: 'PT' }, link: { url: 'https://submilli.ai' } } } },
                                        { startIndex: 6, endIndex: 7, autoText: { type: 'PAGE_NUMBER' } },
                                        { startIndex: 7, endIndex: 8, pageBreak: {} },
                                        { startIndex: 8, endIndex: 9, columnBreak: {} },
                                        { startIndex: 9, endIndex: 10, footnoteReference: { footnoteId: 'fn1', footnoteNumber: '1' } },
                                        { startIndex: 10, endIndex: 11, horizontalRule: {} },
                                        { startIndex: 11, endIndex: 12, equation: {} },
                                        { startIndex: 12, endIndex: 13, inlineObjectElement: { inlineObjectId: 'img1' } },
                                        { startIndex: 13, endIndex: 14, person: { personId: 'p1', personProperties: { email: 'ada@example.com', name: 'Ada' } } },
                                        { startIndex: 14, endIndex: 15, richLink: { richLinkId: 'rl1', richLinkProperties: { title: 'Spec', uri: 'https://example.com/spec', mimeType: 'application/pdf' } } },
                                        { startIndex: 15, endIndex: 16, dateElement: { dateId: 'd1', dateElementProperties: { displayText: 'Nov 30, 2026', timestamp: '2026-11-30T00:00:00Z', dateFormat: 'DATE_FORMAT_MONTH_DAY_YEAR_ABBREVIATED' } } },
                                    ],
                                },
                            },
                            { startIndex: 30, endIndex: 35, tableOfContents: { content: [] } },
                        ],
                    },
                    headers: { h1: { headerId: 'h1', content: [] } },
                    footers: { f1: { footerId: 'f1', content: [] } },
                    footnotes: { fn1: { footnoteId: 'fn1', content: [] } },
                    inlineObjects: {
                        img1: {
                            objectId: 'img1',
                            inlineObjectProperties: {
                                embeddedObject: {
                                    title: 'Logo',
                                    imageProperties: { contentUri: 'https://example.com/logo.png' },
                                    size: { width: { magnitude: 100, unit: 'PT' }, height: { magnitude: 50, unit: 'PT' } },
                                },
                            },
                        },
                    },
                    namedRanges: {
                        intro: { namedRanges: [{ namedRangeId: 'nr1', name: 'intro', ranges: [{ startIndex: 1, endIndex: 6 }] }] },
                    },
                },
                childTabs: [],
            },
        ],
    }));

    const doc = docs.getDocument('https://docs.google.com/document/d/doc1/edit?tab=t.0');
    assert.equal(checks[0].capability, 'submilli/google-docs.getDocument');
    assert.equal(checks[0].context.documentId, 'doc1');
    assert.equal(doc.documentId, 'doc1');
    assert.equal(doc.revisionId, 'rev-42');
    const body = doc.tabs[0].documentTab.body.content;
    assert.equal(body[0].kind, 'sectionBreak');
    assert.equal(body[0].sectionBreak.sectionStyle.marginTopPt, 72);
    assert.equal(body[1].kind, 'paragraph');
    const els = body[1].paragraph.elements;
    assert.deepEqual(
        els.map((e) => e.content.kind),
        ['textRun', 'autoText', 'pageBreak', 'columnBreak', 'footnoteReference', 'horizontalRule', 'equation', 'inlineObject', 'person', 'richLink', 'date'],
    );
    // Omitted RGB channels default to 0 -> #000000
    assert.equal(els[0].textStyle.foregroundColor, '#000000');
    assert.equal(els[0].textStyle.fontSizePt, 14);
    assert.equal(els[0].textStyle.link.url, 'https://submilli.ai');
    assert.equal(els[8].content.email, 'ada@example.com');
    assert.equal(els[9].content.title, 'Spec');
    assert.equal(els[10].content.displayText, 'Nov 30, 2026');
    assert.equal(body[2].kind, 'tableOfContents');
    assert.equal(doc.tabs[0].documentTab.segments.get('h1').kind, 'header');
    assert.equal(doc.tabs[0].documentTab.segments.get('f1').kind, 'footer');
    assert.equal(doc.tabs[0].documentTab.segments.get('fn1').kind, 'footnote');
    assert.equal(doc.tabs[0].documentTab.inlineObjects.get('img1').embeddedObject.size.widthPt, 100);
    assert.equal(doc.tabs[0].documentTab.namedRanges.get('intro')[0].namedRangeId, 'nr1');
});

test('batchUpdate encodes style patches with auto field masks, null clearing, and default tabId', () => {
    reset();
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        writeControl: { requiredRevisionId: 'rev-2' },
        replies: [
            {},
            { createNamedRange: { namedRangeId: 'nr_1' } },
            { addDocumentTab: { tabProperties: { tabId: 't.new', title: 'Specs', index: 1, nestingLevel: 0 } } },
        ],
    }));

    const res = docs.batchUpdate('doc1', [
        {
            kind: 'updateTextStyle',
            range: { startIndex: 1, endIndex: 10 },
            style: { bold: true, foregroundColor: '#1a73e8', fontSizePt: 12, link: null },
        },
        {
            kind: 'createNamedRange',
            name: 'summary',
            range: { startIndex: 1, endIndex: 10 },
        },
        {
            kind: 'addDocumentTab',
            title: 'Specs',
            iconEmoji: '🚀',
        },
    ], { tabId: 't.0', requiredRevisionId: 'rev-1' });

    assert.equal(res.revisionId, 'rev-2');
    assert.equal(res.replies[0].kind, 'empty');
    assert.equal(res.replies[1].namedRangeId, 'nr_1');
    assert.equal(res.replies[2].tabProperties.tabId, 't.new');

    const sent = requests[0].body;
    assert.deepEqual(sent.writeControl, { requiredRevisionId: 'rev-1' });
    const uts = sent.requests[0].updateTextStyle;
    assert.equal(uts.range.tabId, 't.0');
    assert.equal(uts.fields, 'bold,foregroundColor,fontSize,link');
    assert.equal(uts.textStyle.bold, true);
    assert.equal(uts.textStyle.fontSize.magnitude, 12);
    assert.equal(uts.textStyle.fontSize.unit, 'PT');
    assert.equal('link' in uts.textStyle, false, 'null link is omitted from body while present in fields mask');
});

test('batchUpdate encodes all remaining DocUpdate variants cleanly', () => {
    reset();
    const updates = [
        { kind: 'insertText', location: { endOfSegment: true }, text: 'hi' },
        { kind: 'deleteContentRange', range: { startIndex: 1, endIndex: 3 } },
        { kind: 'replaceAllText', find: 'a', replace: 'b', matchCase: true },
        { kind: 'updateParagraphStyle', range: { startIndex: 1, endIndex: 5 }, style: { alignment: 'CENTER', shadingColor: null } },
        { kind: 'createParagraphBullets', range: { startIndex: 1, endIndex: 5 }, bulletPreset: 'BULLET_CHECKBOX' },
        { kind: 'deleteParagraphBullets', range: { startIndex: 1, endIndex: 5 } },
        { kind: 'updateSectionStyle', range: { startIndex: 0, endIndex: 1 }, style: { marginTopPt: 36 } },
        { kind: 'updateDocumentStyle', style: { backgroundColor: '#ffffff', pageSize: { widthPt: 612, heightPt: 792 } } },
        { kind: 'insertPageBreak', location: { index: 5 } },
        { kind: 'insertSectionBreak', location: { index: 5 }, sectionType: 'NEXT_PAGE' },
        { kind: 'insertInlineImage', location: { index: 5 }, uri: 'https://example.com/a.png', widthPt: 200 },
        { kind: 'replaceImage', imageObjectId: 'img1', uri: 'https://example.com/b.png', imageReplaceMethod: 'CENTER_CROPPED' },
        { kind: 'deletePositionedObject', objectId: 'po1' },
        { kind: 'insertTable', location: { index: 5 }, rows: 2, columns: 3 },
        { kind: 'insertTableRow', tableCellLocation: { tableStartLocation: { index: 5 }, rowIndex: 0, columnIndex: 0 }, insertBelow: true },
        { kind: 'insertTableColumn', tableCellLocation: { tableStartLocation: { index: 5 }, rowIndex: 0, columnIndex: 0 }, insertRight: true },
        { kind: 'deleteTableRow', tableCellLocation: { tableStartLocation: { index: 5 }, rowIndex: 0, columnIndex: 0 } },
        { kind: 'deleteTableColumn', tableCellLocation: { tableStartLocation: { index: 5 }, rowIndex: 0, columnIndex: 0 } },
        { kind: 'updateTableCellStyle', tableStartLocation: { index: 5 }, style: { backgroundColor: '#eee', paddingTopPt: 4 } },
        { kind: 'updateTableRowStyle', tableStartLocation: { index: 5 }, rowIndices: [0], style: { tableHeader: true, minRowHeightPt: 24 } },
        { kind: 'updateTableColumnProperties', tableStartLocation: { index: 5 }, columnIndices: [0], properties: { widthType: 'FIXED_WIDTH', widthPt: 120 } },
        { kind: 'mergeTableCells', tableRange: { tableCellLocation: { tableStartLocation: { index: 5 }, rowIndex: 0, columnIndex: 0 }, rowSpan: 1, columnSpan: 2 } },
        { kind: 'unmergeTableCells', tableRange: { tableCellLocation: { tableStartLocation: { index: 5 }, rowIndex: 0, columnIndex: 0 }, rowSpan: 1, columnSpan: 2 } },
        { kind: 'pinTableHeaderRows', tableStartLocation: { index: 5 }, pinnedHeaderRowsCount: 1 },
        { kind: 'createHeader', type: 'DEFAULT' },
        { kind: 'deleteHeader', headerId: 'h1' },
        { kind: 'createFooter', type: 'DEFAULT' },
        { kind: 'deleteFooter', footerId: 'f1' },
        { kind: 'createFootnote', location: { index: 5 } },
        { kind: 'deleteNamedRange', name: 'summary' },
        { kind: 'replaceNamedRangeContent', namedRangeName: 'summary', text: 'new text' },
        { kind: 'insertDate', location: { index: 5 }, timestamp: '2026-11-30T12:00:00Z', dateFormat: 'DATE_FORMAT_ISO8601' },
        { kind: 'insertPerson', location: { index: 5 }, email: 'ada@example.com' },
        { kind: 'deleteTab', tabId: 't.1' },
        { kind: 'updateDocumentTabProperties', tabId: 't.0', properties: { title: 'Renamed', iconEmoji: null } },
    ];
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        writeControl: { requiredRevisionId: 'rev-99' },
        replies: updates.map(() => ({})),
    }));

    const res = docs.batchUpdate('doc1', updates, { tabId: 't.2' });
    assert.equal(res.replies.length, updates.length);
    const reqs = requests[0].body.requests;
    assert.equal(reqs.length, updates.length);
    assert.equal(reqs[3].updateParagraphStyle.fields, 'alignment,shading.backgroundColor');
    assert.equal(reqs[7].updateDocumentStyle.fields, 'background.color,pageSize');
    assert.deepEqual(reqs[24].createHeader.sectionBreakLocation, { index: 0, tabId: 't.2' });
    assert.deepEqual(reqs[26].createFooter.sectionBreakLocation, { index: 0, tabId: 't.2' });
    assert.equal(reqs[34].updateDocumentTabProperties.fields, 'title,iconEmoji');
});

test('insertBlocks handles empty header segment at index 0 and advances cursor by 2 after pageBreak/sectionBreak', () => {
    reset();
    on('GET', 'documents/doc1?includeTabsContent=true', reply(200, {
        documentId: 'doc1',
        title: 'Doc',
        revisionId: 'r1',
        tabs: [{
            tabProperties: { tabId: 't.0', title: 'Main', index: 0, nestingLevel: 0 },
            documentTab: {
                body: {
                    content: [
                        { startIndex: 0, endIndex: 1, sectionBreak: {} },
                        { startIndex: 1, endIndex: 7, paragraph: { elements: [{ startIndex: 1, endIndex: 7, textRun: { content: 'Hello\n' } }] } },
                    ],
                },
                headers: {
                    h1: {
                        headerId: 'h1',
                        content: [{ startIndex: 0, endIndex: 1, paragraph: { elements: [{ startIndex: 0, endIndex: 1, textRun: { content: '\n' } }] } }],
                    },
                },
            },
            childTabs: [],
        }],
    }));
    on('POST', 'documents/doc1:batchUpdate', (sent) => reply(200, {
        documentId: 'doc1',
        writeControl: { requiredRevisionId: 'r2' },
        replies: sent.body.requests.map(() => ({})),
    }));

    // 1) Empty header segment must insert at index 0 (not clamped to 1).
    docs.insertBlocks('doc1', { endOfSegment: true, segmentId: 'h1' }, [{ kind: 'paragraph', content: 'CONFIDENTIAL' }]);
    const headerPost = requests.find((r) => r.method === 'POST');
    assert.deepEqual(headerPost.body.requests[0].insertText.location, { index: 0, segmentId: 'h1', tabId: 't.0' });

    // 2) Explicit index insert: pageBreak + paragraph + sectionBreak + paragraph advances by 2 after breaks.
    requests = [];
    docs.insertBlocks('doc1', { index: 1 }, [
        { kind: 'pageBreak' },
        { kind: 'paragraph', content: 'Page 2' },
        { kind: 'sectionBreak', sectionType: 'NEXT_PAGE' },
        { kind: 'paragraph', content: 'Sec 2' },
    ]);
    const posts = requests.filter((r) => r.method === 'POST');
    assert.equal(posts.length, 4);
    assert.equal(posts[0].body.requests[0].insertPageBreak.location.index, 1);
    assert.equal(posts[1].body.requests[0].insertText.location.index, 3);
    // "Page 2\n" = 7 chars -> cursor = 10
    assert.equal(posts[2].body.requests[0].insertSectionBreak.location.index, 10);
    assert.equal(posts[3].body.requests[0].insertText.location.index, 12);
});

test('appendBlocks clears inherited bullets, skips pinHeaderRow on header-only table, and locks table population to readback revisionId', () => {
    reset();
    let getCount = 0;
    on('GET', 'documents/doc1?includeTabsContent=true', () => {
        getCount += 1;
        if (getCount === 1) {
            return reply(200, {
                documentId: 'doc1',
                title: 'Bulleted',
                revisionId: 'r1',
                tabs: [{
                    tabProperties: { tabId: 't.0', title: 'Main', index: 0, nestingLevel: 0 },
                    documentTab: {
                        body: {
                            content: [
                                { startIndex: 0, endIndex: 1, sectionBreak: {} },
                                {
                                    startIndex: 1,
                                    endIndex: 7,
                                    paragraph: {
                                        bullet: { listId: 'kix.list1', nestingLevel: 0 },
                                        elements: [{ startIndex: 1, endIndex: 7, textRun: { content: 'Item1\n' } }],
                                    },
                                },
                            ],
                        },
                    },
                    childTabs: [],
                }],
            });
        }
        return reply(200, {
            documentId: 'doc1',
            title: 'Bulleted',
            revisionId: 'r-after-table',
            tabs: [{
                tabProperties: { tabId: 't.0', title: 'Main', index: 0, nestingLevel: 0 },
                documentTab: {
                    body: {
                        content: [
                            { startIndex: 0, endIndex: 1, sectionBreak: {} },
                            {
                                startIndex: 20,
                                endIndex: 30,
                                table: {
                                    rows: 1,
                                    columns: 2,
                                    tableRows: [{
                                        startIndex: 21, endIndex: 29, tableCells: [
                                            { startIndex: 22, endIndex: 25, content: [{ startIndex: 23, endIndex: 24, paragraph: { elements: [{ startIndex: 23, endIndex: 24, textRun: { content: '\n' } }] } }] },
                                            { startIndex: 25, endIndex: 28, content: [{ startIndex: 26, endIndex: 27, paragraph: { elements: [{ startIndex: 26, endIndex: 27, textRun: { content: '\n' } }] } }] },
                                        ],
                                    }],
                                },
                            },
                        ],
                    },
                },
                childTabs: [],
            }],
        });
    });
    let batchCount = 0;
    on('POST', 'documents/doc1:batchUpdate', (sent) => {
        batchCount += 1;
        return reply(200, {
            documentId: 'doc1',
            writeControl: { requiredRevisionId: 'r-batch-' + batchCount },
            replies: sent.body.requests.map(() => ({})),
        });
    });

    docs.appendBlocks('doc1', [
        { kind: 'heading', level: 2, content: 'Summary\rLine' },
        { kind: 'table', headers: ['Col A', 'Col B'], rows: [] },
    ], { requiredRevisionId: 'r1' });

    const posts = requests.filter((r) => r.method === 'POST');
    assert.equal(posts.length, 3);
    // Batch 1 prepends \n (non-empty last paragraph), normalizes \r -> space, and deletes inherited bullets
    // on both the inserted paragraph [7, 20) and the shifted trailing sentinel [20, 20).
    assert.equal(posts[0].body.requests[0].insertText.text, '\nSummary Line\n');
    assert.deepEqual(posts[0].body.writeControl, { requiredRevisionId: 'r1' });
    const deletes = posts[0].body.requests.filter((r) => r.deleteParagraphBullets !== undefined);
    assert.equal(deletes.length, 2);
    assert.deepEqual(deletes[0].deleteParagraphBullets.range, { startIndex: 7, endIndex: 20, tabId: 't.0' });
    assert.deepEqual(deletes[1].deleteParagraphBullets.range, { startIndex: 20, endIndex: 20, tabId: 't.0' });
    // Batch 2 chains revision from batch 1.
    assert.deepEqual(posts[1].body.writeControl, { requiredRevisionId: 'r-batch-1' });
    // Batch 3 locks to table readback revision and omits pinTableHeaderRows for header-only table.
    assert.deepEqual(posts[2].body.writeControl, { requiredRevisionId: 'r-after-table' });
    assert.equal(posts[2].body.requests.some((r) => r.pinTableHeaderRows !== undefined), false);
});

test('inherited bullet clearing covers lists, leading images, trailing sentinels, and multi-block explicit-index inserts', () => {
    reset();
    const bulletedDoc = {
        documentId: 'doc1',
        title: 'Bulleted',
        revisionId: 'r1',
        tabs: [{
            tabProperties: { tabId: 't.0', title: 'Main', index: 0, nestingLevel: 0 },
            documentTab: {
                body: {
                    content: [
                        { startIndex: 0, endIndex: 1, sectionBreak: {} },
                        {
                            startIndex: 1,
                            endIndex: 13,
                            paragraph: {
                                bullet: { listId: 'kix.list1', nestingLevel: 0 },
                                elements: [{ startIndex: 1, endIndex: 13, textRun: { content: 'Hello world\n' } }],
                            },
                        },
                    ],
                },
            },
            childTabs: [],
        }],
    };
    on('GET', 'documents/doc1?includeTabsContent=true', reply(200, bulletedDoc));
    on('POST', 'documents/doc1:batchUpdate', (sent) => reply(200, {
        documentId: 'doc1',
        writeControl: { requiredRevisionId: 'r2' },
        replies: sent.body.requests.map(() => ({})),
    }));

    // 1) Appending a nested list onto a bulleted paragraph deletes bullets before createParagraphBullets
    //    and clears the shifted trailing sentinel paragraph.
    docs.appendBlocks('doc1', [
        { kind: 'bulletList', items: [{ content: 'Top', children: [{ content: 'Sub' }] }] },
    ]);
    const listBatch = requests.find((r) => r.method === 'POST').body.requests;
    const delIdx = listBatch.findIndex((r) => r.deleteParagraphBullets !== undefined);
    const createIdx = listBatch.findIndex((r) => r.createParagraphBullets !== undefined);
    assert.ok(delIdx >= 0 && createIdx > delIdx, 'deleteParagraphBullets runs before createParagraphBullets');
    const listDeletes = listBatch.filter((r) => r.deleteParagraphBullets !== undefined);
    assert.equal(listDeletes.length, 2);
    // cursor starts at 12, prepends \n -> 13; "Top\n\tSub\n" = 9 chars -> end 22; sentinel at [22, 22).
    assert.deepEqual(listDeletes[0].deleteParagraphBullets.range, { startIndex: 13, endIndex: 22, tabId: 't.0' });
    assert.deepEqual(listDeletes[1].deleteParagraphBullets.range, { startIndex: 22, endIndex: 22, tabId: 't.0' });

    // 2) Appending an image directly onto a bulleted paragraph clears bullets on both the image and sentinel.
    requests = [];
    docs.appendBlocks('doc1', [{ kind: 'image', uri: 'https://example.com/a.png' }]);
    const imgBatch = requests.find((r) => r.method === 'POST').body.requests;
    const imgDeletes = imgBatch.filter((r) => r.deleteParagraphBullets !== undefined);
    assert.equal(imgDeletes.length, 2);
    // cursor starts at 12, prepends \n -> 13; image + \n -> [13, 15); sentinel [15, 15).
    assert.deepEqual(imgDeletes[0].deleteParagraphBullets.range, { startIndex: 13, endIndex: 15, tabId: 't.0' });
    assert.deepEqual(imgDeletes[1].deleteParagraphBullets.range, { startIndex: 15, endIndex: 15, tabId: 't.0' });

    // 3) Explicit-index multi-block insert inside a bulleted paragraph preserves bullet clearing
    //    across text chunk -> image -> subsequent text chunk without touching the remaining tail.
    requests = [];
    docs.insertBlocks('doc1', { index: 6 }, [
        { kind: 'paragraph', content: 'Mid' },
        { kind: 'image', uri: 'https://example.com/b.png' },
        { kind: 'paragraph', content: 'After' },
    ]);
    const posts = requests.filter((r) => r.method === 'POST');
    assert.equal(posts.length, 3);
    // Chunk 1: "Mid\n" at [6, 10) -> single deleteParagraphBullets [6, 10) (no trailing sentinel delete).
    const p1Deletes = posts[0].body.requests.filter((r) => r.deleteParagraphBullets !== undefined);
    assert.equal(p1Deletes.length, 1);
    assert.deepEqual(p1Deletes[0].deleteParagraphBullets.range, { startIndex: 6, endIndex: 10, tabId: 't.0' });
    // Chunk 2: image at [10, 12) -> single deleteParagraphBullets [10, 12).
    const p2Deletes = posts[1].body.requests.filter((r) => r.deleteParagraphBullets !== undefined);
    assert.equal(p2Deletes.length, 1);
    assert.deepEqual(p2Deletes[0].deleteParagraphBullets.range, { startIndex: 10, endIndex: 12, tabId: 't.0' });
    // Chunk 3: "After\n" at [12, 18) -> still clears inherited bullet on [12, 18).
    const p3Deletes = posts[2].body.requests.filter((r) => r.deleteParagraphBullets !== undefined);
    assert.equal(p3Deletes.length, 1);
    assert.deepEqual(p3Deletes[0].deleteParagraphBullets.range, { startIndex: 12, endIndex: 18, tabId: 't.0' });
});

test('createDocument, replaceAllText, proto3 0pt dimensions, and error decoding paths', () => {
    reset();
    // Legacy single-tab createDocument payload without `tabs`, plus proto3 0pt dimension `{ unit: "PT" }`.
    on('POST', 'documents', reply(200, {
        documentId: 'new-doc',
        title: 'Fresh',
        revisionId: 'rev0',
        body: {
            content: [
                { startIndex: 0, endIndex: 1, sectionBreak: { sectionStyle: { marginTop: { unit: 'PT' } } } },
                { startIndex: 1, endIndex: 2, paragraph: { paragraphStyle: { spaceAbove: { unit: 'PT' } }, elements: [{ startIndex: 1, endIndex: 2, textRun: { content: '\n' } }] } },
            ],
        },
    }));
    const created = docs.createDocument('Fresh');
    assert.equal(created.tabs.length, 1);
    assert.equal(created.tabs[0].documentTab.body.content[0].sectionBreak.sectionStyle.marginTopPt, 0);
    assert.equal(created.tabs[0].documentTab.body.content[1].paragraph.paragraphStyle.spaceAbovePt, 0);

    // Pre-flight validation stops invalid blocks before POST documents.
    requests = [];
    assert.throws(() => docs.createDocument('Bad', { blocks: [{ kind: 'image', uri: 'ftp://bad/a.png' }] }), /DocsError|Image URI/);
    assert.equal(requests.length, 0);

    // replaceAllText aggregates per-rule occurrences and inherits default tabIds.
    on('POST', 'documents/new-doc:batchUpdate', reply(200, {
        documentId: 'new-doc',
        writeControl: { requiredRevisionId: 'rev1' },
        replies: [{ replaceAllText: { occurrencesChanged: 3 } }, { replaceAllText: { occurrencesChanged: 1 } }],
    }));
    const rep = docs.replaceAllText('new-doc', [
        { find: '{{A}}', replace: '1' },
        { find: '{{B}}', replace: '2', tabIds: ['t.custom'] },
    ], { tabIds: ['t.0'] });
    assert.equal(rep.totalOccurrencesChanged, 4);
    assert.deepEqual(rep.occurrencesByRule, [3, 1]);
    assert.deepEqual(requests[0].body.requests[0].replaceAllText.tabsCriteria, { tabIds: ['t.0'] });
    assert.deepEqual(requests[0].body.requests[1].replaceAllText.tabsCriteria, { tabIds: ['t.custom'] });

    // Error decoding: 404 -> null, leading whitespace + empty reason -> falls back to status, non-JSON 502 -> http_error.
    assert.equal(docs.getDocument('missing-doc'), null);
    on('GET', 'documents/err2?includeTabsContent=true', () => reply(403, '\n  {"error":{"status":"PERMISSION_DENIED","message":"Denied","errors":[{"reason":""}]}}'));
    assert.throws(() => docs.getDocument('err2'), (err) => err.code === 'PERMISSION_DENIED' && err.status === 403);
    on('GET', 'documents/err3?includeTabsContent=true', () => reply(502, '<html>Bad Gateway</html>'));
    assert.throws(() => docs.getDocument('err3'), (err) => err.code === 'http_error' && err.status === 502);
    on('GET', 'documents/err4?includeTabsContent=true', () => reply(200, 'not-json'));
    assert.throws(() => docs.getDocument('err4'), (err) => err.code === 'invalid_response' && err.status === 200);
});

test('appendBlocks compiles text + nested list + 2-step table population in reverse cell order', () => {
    reset();
    let getCount = 0;
    on('GET', 'documents/doc1?includeTabsContent=true', () => {
        getCount += 1;
        if (getCount === 1) {
            return reply(200, {
                documentId: 'doc1',
                title: 'Empty',
                revisionId: 'r1',
                tabs: [{
                    tabProperties: { tabId: 't.0', title: 'Tab 1', index: 0, nestingLevel: 0 },
                    documentTab: {
                        body: {
                            content: [
                                { startIndex: 0, endIndex: 1, sectionBreak: {} },
                                { startIndex: 1, endIndex: 2, paragraph: { elements: [{ startIndex: 1, endIndex: 2, textRun: { content: '\n' } }] } },
                            ],
                        },
                    },
                    childTabs: [],
                }],
            });
        }
        // After insertTable at cursor
        return reply(200, {
            documentId: 'doc1',
            title: 'Empty',
            revisionId: 'r3',
            tabs: [{
                tabProperties: { tabId: 't.0', title: 'Tab 1', index: 0, nestingLevel: 0 },
                documentTab: {
                    body: {
                        content: [
                            { startIndex: 0, endIndex: 1, sectionBreak: {} },
                            {
                                startIndex: 20,
                                endIndex: 40,
                                table: {
                                    rows: 2,
                                    columns: 2,
                                    tableRows: [
                                        {
                                            startIndex: 21, endIndex: 30, tableCells: [
                                                { startIndex: 22, endIndex: 26, content: [{ startIndex: 23, endIndex: 25, paragraph: { elements: [{ startIndex: 23, endIndex: 25, textRun: { content: '\n' } }] } }] },
                                                { startIndex: 26, endIndex: 30, content: [{ startIndex: 27, endIndex: 29, paragraph: { elements: [{ startIndex: 27, endIndex: 29, textRun: { content: '\n' } }] } }] },
                                            ],
                                        },
                                        {
                                            startIndex: 30, endIndex: 39, tableCells: [
                                                { startIndex: 31, endIndex: 35, content: [{ startIndex: 32, endIndex: 34, paragraph: { elements: [{ startIndex: 32, endIndex: 34, textRun: { content: '\n' } }] } }] },
                                                { startIndex: 35, endIndex: 39, content: [{ startIndex: 36, endIndex: 38, paragraph: { elements: [{ startIndex: 36, endIndex: 38, textRun: { content: '\n' } }] } }] },
                                            ],
                                        },
                                    ],
                                },
                            },
                        ],
                    },
                },
                childTabs: [],
            }],
        });
    });
    let batchNum = 0;
    on('POST', 'documents/doc1:batchUpdate', (sent) => {
        batchNum += 1;
        return reply(200, {
            documentId: 'doc1',
            writeControl: { requiredRevisionId: 'r' + (batchNum + 1) },
            replies: sent.body.requests.map(() => ({})),
        });
    });

    const result = docs.appendBlocks('doc1', [
        { kind: 'heading', level: 1, content: 'Plan' },
        { kind: 'bulletList', items: [{ content: 'Top', children: [{ content: 'Sub' }] }] },
        { kind: 'table', headers: ['A', 'B'], rows: [['1', '2']] },
    ]);

    assert.equal(result.documentId, 'doc1');
    const posts = requests.filter((r) => r.method === 'POST');
    assert.equal(posts.length, 3, '1 text+list batch, 1 insertTable batch, 1 populate-table batch');
    // Batch 1: insertText + 3 paragraph styles + createParagraphBullets
    assert.equal(posts[0].body.requests[0].insertText.text, 'Plan\nTop\n\tSub\n');
    // Batch 2: insertTable 2x2 at index 14 (1 + 14 - 1 stripped tab)
    assert.equal(posts[1].body.requests[0].insertTable.location.index, 14);
    assert.equal(posts[1].body.requests[0].insertTable.rows, 2);
    assert.equal(posts[1].body.requests[0].insertTable.columns, 2);
    // Batch 3: cells populated in reverse order (36, 32, 27, 23) + header style + pinTableHeaderRows
    const insertCellIndices = posts[2].body.requests
        .filter((r) => r.insertText)
        .map((r) => r.insertText.location.index);
    assert.deepEqual(insertCellIndices, [36, 32, 27, 23]);
    assert.ok(posts[2].body.requests.some((r) => r.pinTableHeaderRows?.pinnedHeaderRowsCount === 1));
});

test('post-table continuation, pageBreak/sectionBreak bullet clearing, bulleted table cells, null clears, and tab/segment errors', () => {
    reset();
    let getCount = 0;
    on('GET', 'documents/doc1?includeTabsContent=true', () => {
        getCount += 1;
        // Return a doc with a bulleted paragraph and a table containing a bulleted cell at [23, 30)
        // plus a bulleted paragraph at [40, 48) right after the table.
        return reply(200, {
            documentId: 'doc1',
            title: 'Complex',
            revisionId: 'r' + getCount,
            tabs: [{
                tabProperties: { tabId: 't.0', title: 'Main', index: 0, nestingLevel: 0 },
                documentTab: {
                    body: {
                        content: [
                            { startIndex: 0, endIndex: 1, sectionBreak: {} },
                            {
                                startIndex: 1,
                                endIndex: 10,
                                paragraph: {
                                    bullet: { listId: 'kix.1', nestingLevel: 0 },
                                    elements: [{ startIndex: 1, endIndex: 10, textRun: { content: 'Bulleted\n' } }],
                                },
                            },
                            {
                                startIndex: 20,
                                endIndex: 40,
                                table: {
                                    rows: 1,
                                    columns: 1,
                                    tableRows: [{
                                        startIndex: 21, endIndex: 39, tableCells: [{
                                            startIndex: 22, endIndex: 39, content: [{
                                                startIndex: 23, endIndex: 30,
                                                paragraph: {
                                                    bullet: { listId: 'kix.cell', nestingLevel: 0 },
                                                    elements: [{ startIndex: 23, endIndex: 30, textRun: { content: 'Cell 1\n' } }],
                                                },
                                            }],
                                        }],
                                    }],
                                },
                            },
                            {
                                startIndex: 40,
                                endIndex: 48,
                                paragraph: {
                                    bullet: { listId: 'kix.2', nestingLevel: 0 },
                                    elements: [{ startIndex: 40, endIndex: 48, textRun: { content: 'After T\n' } }],
                                },
                            },
                        ],
                    },
                },
                childTabs: [],
            }],
        });
    });
    on('POST', 'documents/doc1:batchUpdate', (sent) => reply(200, {
        documentId: 'doc1',
        writeControl: { requiredRevisionId: 'r-next' },
        replies: sent.body.requests.map(() => ({})),
    }));

    // 1) Explicit-index [table, paragraph] re-reads after table, jumps cursor to table.endIndex (40),
    //    and detects bulleted paragraph at 40 via paragraphAtIndexHasBullet.
    docs.insertBlocks('doc1', { index: 1 }, [
        { kind: 'table', rows: [['X']] },
        { kind: 'paragraph', content: 'PostTable' },
    ]);
    const posts1 = requests.filter((r) => r.method === 'POST');
    assert.equal(posts1.length, 3);
    assert.equal(posts1[2].body.requests[0].insertText.location.index, 40);
    assert.ok(posts1[2].body.requests.some((r) => r.deleteParagraphBullets?.range?.startIndex === 40));

    // 2) Inserting into a bulleted table cell (index 23) detects bullet inside table cell.
    requests = [];
    docs.insertBlocks('doc1', { index: 23 }, [{ kind: 'paragraph', content: 'Plain' }]);
    const cellPost = requests.find((r) => r.method === 'POST').body.requests;
    assert.deepEqual(
        cellPost.filter((r) => r.deleteParagraphBullets).map((r) => r.deleteParagraphBullets.range),
        [{ startIndex: 23, endIndex: 29, tabId: 't.0' }],
    );

    // 3) Appending pageBreak and sectionBreak onto a bulleted doc clears bullets accurately
    //    (sectionBreak clears [cursor, cursor + 1) + sentinel [cursor + 2, cursor + 2) without touching break).
    requests = [];
    docs.appendBlocks('doc1', [{ kind: 'pageBreak' }]);
    const pbDeletes = requests.find((r) => r.method === 'POST').body.requests
        .filter((r) => r.deleteParagraphBullets)
        .map((r) => r.deleteParagraphBullets.range);
    // cursor starts at 47, prepends \n -> 48; pageBreak occupies [48, 50), sentinel at [50, 50).
    assert.deepEqual(pbDeletes, [
        { startIndex: 48, endIndex: 50, tabId: 't.0' },
        { startIndex: 50, endIndex: 50, tabId: 't.0' },
    ]);

    requests = [];
    docs.appendBlocks('doc1', [{ kind: 'sectionBreak', sectionType: 'NEXT_PAGE' }]);
    const sbDeletes = requests.find((r) => r.method === 'POST').body.requests
        .filter((r) => r.deleteParagraphBullets)
        .map((r) => r.deleteParagraphBullets.range);
    assert.deepEqual(sbDeletes, [
        { startIndex: 48, endIndex: 49, tabId: 't.0' },
        { startIndex: 50, endIndex: 50, tabId: 't.0' },
    ]);

    // 4) Missing tab and missing segment raise typed DocsError codes.
    assert.throws(() => docs.appendBlocks('doc1', [{ kind: 'paragraph', content: 'x' }], { tabId: 't.missing' }), (e) => e.code === 'tab_not_found');
    assert.throws(() => docs.insertBlocks('doc1', { endOfSegment: true, segmentId: 'h.missing' }, [{ kind: 'paragraph', content: 'x' }]), (e) => e.code === 'segment_not_found');

    // 5) null-clearing across style patches sets fields without populated values.
    requests = [];
    docs.batchUpdate('doc1', [
        { kind: 'updateTextStyle', range: { startIndex: 1, endIndex: 5 }, style: { backgroundColor: null, foregroundColor: null, fontSizePt: null, fontFamily: null } },
        { kind: 'updateParagraphStyle', range: { startIndex: 1, endIndex: 5 }, style: { borderTop: null } },
        { kind: 'updateSectionStyle', range: { startIndex: 0, endIndex: 1 }, style: { pageNumberStart: null } },
        { kind: 'updateDocumentStyle', style: { backgroundColor: null, pageNumberStart: null } },
        { kind: 'updateTableCellStyle', tableStartLocation: { index: 20 }, style: { backgroundColor: null, borderTop: null } },
        { kind: 'updateDocumentTabProperties', tabId: 't.0', properties: { parentTabId: null } },
    ]);
    const nullReqs = requests.find((r) => r.method === 'POST').body.requests;
    assert.equal(nullReqs[0].updateTextStyle.fields, 'backgroundColor,foregroundColor,fontSize,weightedFontFamily');
    assert.deepEqual(nullReqs[0].updateTextStyle.textStyle, {});
    assert.equal(nullReqs[1].updateParagraphStyle.fields, 'borderTop');
    assert.deepEqual(nullReqs[1].updateParagraphStyle.paragraphStyle, {});
    assert.equal(nullReqs[2].updateSectionStyle.fields, 'pageNumberStart');
    assert.deepEqual(nullReqs[2].updateSectionStyle.sectionStyle, {});
    assert.equal(nullReqs[3].updateDocumentStyle.fields, 'background.color,pageNumberStart');
    assert.deepEqual(nullReqs[3].updateDocumentStyle.documentStyle, { background: {} });
    assert.equal(nullReqs[4].updateTableCellStyle.fields, 'backgroundColor,borderTop');
    assert.deepEqual(nullReqs[4].updateTableCellStyle.tableCellStyle, {});
    assert.equal(nullReqs[5].updateDocumentTabProperties.fields, 'parentTabId');
    assert.deepEqual(nullReqs[5].updateDocumentTabProperties.tabProperties, { tabId: 't.0' });
});

test('denied capability check sends zero HTTP requests', () => {
    reset();
    denied = (cap) => cap === 'submilli/google-docs.batchUpdate';
    assert.throws(() => {
        docs.batchUpdate('doc1', [{ kind: 'insertText', location: { index: 1 }, text: 'hi' }]);
    }, /Permission denied/);
    assert.equal(requests.length, 0);
});

test('getDocument includeComments auto-sets SUGGESTIONS_INLINE and parses comments, anchors, and suggestions', () => {
    reset();
    on('GET', /^documents\/doc1\?/, reply(200, {
        documentId: 'doc1',
        title: 'Risk Review',
        revisionId: 'rev-7',
        suggestionsViewMode: 'SUGGESTIONS_INLINE',
        commentsViewMode: 'COMMENTS_VIEW_MODE_INCLUDED',
        tabs: [
            {
                tabProperties: { tabId: 't.0', title: 'Main', index: 0, nestingLevel: 0 },
                documentTab: {
                    body: {
                        content: [
                            {
                                startIndex: 1,
                                endIndex: 20,
                                paragraph: {
                                    elements: [{ startIndex: 1, endIndex: 20, textRun: { content: 'overdue risk items\n' } }],
                                },
                            },
                        ],
                    },
                    commentAnchors: {
                        'kix.abc123': {
                            anchorId: 'kix.abc123',
                            ranges: [{ startIndex: 1, endIndex: 19 }],
                        },
                    },
                },
            },
        ],
        comments: [
            {
                commentId: 'c-1',
                anchorId: 'kix.abc123',
                plainTextQuote: 'overdue risk items',
                status: 'OPEN',
                headPost: {
                    postId: 'p-1',
                    content: 'Please assign owners.',
                    contentHtml: 'Please assign owners.',
                    author: { displayName: 'Dana', user: 'users/42', anonymous: false, me: true },
                    createTime: '2026-11-30T10:00:00Z',
                    updateTime: '2026-11-30T10:00:00Z',
                },
                replies: [
                    {
                        postId: 'p-2',
                        content: 'Done!',
                        contentHtml: 'Done!',
                        commentAction: 'RESOLVE',
                        author: { displayName: 'Eli', anonymous: false, me: false },
                        createTime: '2026-11-30T11:00:00Z',
                        updateTime: '2026-11-30T11:00:00Z',
                    },
                ],
            },
        ],
        suggestions: [
            {
                suggestionId: 'suggest.1',
                status: 'OPEN',
                summaryText: 'Replace "overdue" with "prioritized"',
                summaryHtml: 'Replace &quot;overdue&quot; with &quot;prioritized&quot;',
                headPost: {
                    postId: 'sp-1',
                    content: '',
                    contentHtml: '',
                    author: { displayName: 'Dana', anonymous: false, me: true },
                    createTime: '2026-11-30T10:05:00Z',
                    updateTime: '2026-11-30T10:05:00Z',
                },
                replies: [],
            },
        ],
    }));
    const doc = docs.getDocument('doc1', { includeComments: true });
    assert.equal(requests.length, 1);
    const url = new URL(requests[0].url);
    assert.equal(url.searchParams.get('includeTabsContent'), 'true');
    assert.equal(url.searchParams.get('commentsViewMode'), 'COMMENTS_VIEW_MODE_INCLUDED');
    assert.equal(url.searchParams.get('suggestionsViewMode'), 'SUGGESTIONS_INLINE');

    assert.equal(doc.commentsViewMode, 'COMMENTS_VIEW_MODE_INCLUDED');
    assert.equal(doc.comments.length, 1);
    assert.equal(doc.comments[0].commentId, 'c-1');
    assert.equal(doc.comments[0].plainTextQuote, 'overdue risk items');
    assert.equal(doc.comments[0].replies[0].commentAction, 'RESOLVE');
    assert.deepEqual(doc.comments[0].ranges, [{ startIndex: 1, endIndex: 19, segmentId: undefined, tabId: 't.0' }]);
    assert.equal(doc.suggestions.length, 1);
    assert.equal(doc.suggestions[0].suggestionId, 'suggest.1');
    const ranges = docs.getCommentRanges(doc, doc.comments[0]);
    assert.deepEqual(ranges, [{ startIndex: 1, endIndex: 19, segmentId: undefined, tabId: 't.0' }]);
});

test('addComment, replyToComment, comment/suggestion batchUpdate, and writeMode SUGGEST encode and parse accurately', () => {
    reset();
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        writeControl: { requiredRevisionId: 'rev-8' },
        commentUpdateState: 'ALL_SAVED',
        replies: [
            {
                insertComment: {
                    commentThread: {
                        commentId: 'c-new',
                        anchorId: 'kix.new1',
                        plainTextQuote: 'overdue risk items',
                        status: 'OPEN',
                        headPost: {
                            postId: 'p-new',
                            content: 'Follow up here',
                            contentHtml: 'Follow up here',
                            author: { displayName: 'Ada', me: true },
                            createTime: '2026-11-30T12:00:00Z',
                            updateTime: '2026-11-30T12:00:00Z',
                        },
                        replies: [],
                    },
                },
            },
        ],
    }));
    const thread = docs.addComment(
        'https://docs.google.com/document/d/doc1/edit',
        { startIndex: 1, endIndex: 19, tabId: 't.0', segmentId: '' },
        'Follow up here',
        { assigneeEmailAddress: 'owner@example.com', requiredRevisionId: 'rev-7' },
    );
    assert.equal(thread.commentId, 'c-new');
    assert.equal(thread.anchorId, 'kix.new1');
    assert.equal(thread.plainTextQuote, 'overdue risk items');
    assert.deepEqual(checks[0], { capability: 'submilli/google-docs.addComment', context: { documentId: 'doc1' } });
    assert.deepEqual(requests[0].body, {
        requests: [
            {
                insertComment: {
                    range: { startIndex: 1, endIndex: 19, tabId: 't.0' },
                    content: 'Follow up here',
                    assigneeEmailAddress: 'owner@example.com',
                },
            },
        ],
        writeControl: { requiredRevisionId: 'rev-7' },
    });

    // replyToComment
    reset();
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        writeControl: { requiredRevisionId: 'rev-9' },
        commentUpdateState: 'ALL_SAVED',
        replies: [
            {
                addCommentReply: {
                    post: {
                        postId: 'p-rep',
                        content: 'Addressed',
                        contentHtml: 'Addressed',
                        commentAction: 'RESOLVE',
                        author: { displayName: 'Ada', me: true },
                        createTime: '2026-11-30T12:05:00Z',
                        updateTime: '2026-11-30T12:05:00Z',
                    },
                },
            },
        ],
    }));
    const post = docs.replyToComment('doc1', 'c-new', { content: 'Addressed', commentAction: 'RESOLVE' });
    assert.equal(post.postId, 'p-rep');
    assert.equal(post.commentAction, 'RESOLVE');
    assert.deepEqual(checks[0], { capability: 'submilli/google-docs.replyToComment', context: { documentId: 'doc1' } });
    assert.deepEqual(requests[0].body, {
        requests: [
            {
                addCommentReply: {
                    commentId: 'c-new',
                    post: { content: 'Addressed', commentAction: 'RESOLVE' },
                },
            },
        ],
    });

    // ALL_FAILED_UNKNOWN_REASON surfaces a DocsError on addComment
    reset();
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        commentUpdateState: 'ALL_FAILED_UNKNOWN_REASON',
        replies: [{}],
    }));
    assert.throws(
        () => docs.addComment('doc1', { startIndex: 1, endIndex: 5 }, 'Fail me'),
        (e) => e instanceof docs.DocsError && e.code === 'comment_failed',
    );

    // batchUpdate with writeMode: SUGGEST and full comment/suggestion mutations
    reset();
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        writeControl: { requiredRevisionId: 'rev-10' },
        commentUpdateState: 'ALL_SAVED',
        replies: [{}, {}, {}, {}, {}, {}, {}],
        suggestionResponses: [{ createdSuggestionIds: ['suggest.9'] }],
    }));
    const batch = docs.batchUpdate(
        'doc1',
        [
            { kind: 'insertText', location: { index: 1 }, text: 'Suggested: ' },
            { kind: 'updateCommentPost', commentId: 'c-new', postId: 'p-new', content: 'Updated comment' },
            { kind: 'deleteCommentReply', commentId: 'c-new', postId: 'p-rep' },
            { kind: 'deleteComment', commentId: 'c-new' },
            { kind: 'acceptSuggestion', suggestionId: 'suggest.1' },
            { kind: 'rejectSuggestion', suggestionId: 'suggest.2' },
            { kind: 'deleteSuggestion', suggestionId: 'suggest.3' },
        ],
        { writeMode: 'SUGGEST', targetRevisionId: 'rev-9' },
    );
    assert.equal(batch.commentUpdateState, 'ALL_SAVED');
    assert.deepEqual(batch.suggestionResponses[0].createdSuggestionIds, ['suggest.9']);
    assert.deepEqual(requests[0].body.writeControl, { targetRevisionId: 'rev-9', writeMode: 'SUGGEST' });
    assert.deepEqual(requests[0].body.requests[1], {
        updateCommentPost: { commentId: 'c-new', postId: 'p-new', content: 'Updated comment' },
    });
    assert.deepEqual(requests[0].body.requests[2], {
        deleteCommentReply: { commentId: 'c-new', postId: 'p-rep' },
    });
    assert.deepEqual(requests[0].body.requests[3], { deleteComment: { commentId: 'c-new' } });
    assert.deepEqual(requests[0].body.requests[4], { acceptSuggestion: { suggestionId: 'suggest.1' } });
    assert.deepEqual(requests[0].body.requests[5], { rejectSuggestion: { suggestionId: 'suggest.2' } });
    assert.deepEqual(requests[0].body.requests[6], { deleteSuggestion: { suggestionId: 'suggest.3' } });

    // Missing/malformed addCommentReply.post throws invalid_response rather than fabricating an empty CommentPost
    reset();
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        commentUpdateState: 'ALL_SAVED',
        replies: [{ addCommentReply: {} }],
    }));
    assert.throws(
        () => docs.replyToComment('doc1', 'c-new', { content: 'Still here' }),
        (e) => e instanceof docs.DocsError && e.code === 'invalid_response',
    );

    // Exact 2048-byte UTF-8 comment payloads (4-byte emoji and 3-byte lone surrogate) are accepted
    reset();
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        commentUpdateState: 'ALL_SAVED',
        replies: [
            {
                insertComment: {
                    commentThread: {
                        commentId: 'c-2048',
                        anchorId: 'kix.b2048',
                        plainTextQuote: 'x',
                        status: 'OPEN',
                        headPost: { postId: 'p-1', content: 'ok', contentHtml: 'ok', author: { displayName: 'A', me: true } },
                        replies: [],
                    },
                },
            },
        ],
    }));
    assert.equal(docs.addComment('doc1', { startIndex: 1, endIndex: 2 }, '🚀'.repeat(512)).commentId, 'c-2048');
    assert.equal(docs.addComment('doc1', { startIndex: 1, endIndex: 2 }, 'a'.repeat(2045) + '\ud800').commentId, 'c-2048');

    // commentAnchors map uses JSON key even when anchorId is empty/omitted, and getCommentRanges walks nested childTabs
    reset();
    on('GET', /^documents\/doc1\?/, reply(200, {
        documentId: 'doc1',
        title: 'Nested Anchors',
        revisionId: 'rev-11',
        commentsViewMode: 'COMMENTS_VIEW_MODE_INCLUDED',
        suggestionsViewMode: 'SUGGESTIONS_INLINE',
        tabs: [
            {
                tabProperties: { tabId: 't.0', title: 'Parent', index: 0, nestingLevel: 0 },
                documentTab: { body: { content: [] }, commentAnchors: {} },
                childTabs: [
                    {
                        tabProperties: { tabId: 't.child', title: 'Child', index: 0, nestingLevel: 1, parentTabId: 't.0' },
                        documentTab: {
                            body: { content: [] },
                            commentAnchors: {
                                'kix.child': { anchorId: '', ranges: [{ startIndex: 3, endIndex: 9 }] },
                            },
                        },
                    },
                ],
            },
        ],
        comments: [
            {
                commentId: 'c-child',
                anchorId: 'kix.child',
                plainTextQuote: 'nested',
                status: 'OPEN',
                headPost: { postId: 'p-c', content: 'In child tab', contentHtml: 'In child tab', author: { displayName: 'A' } },
                replies: [null, 'bad-item', { postId: 'p-r', content: 'Valid reply', contentHtml: 'Valid reply', author: { displayName: 'B' } }],
            },
        ],
    }));
    const nested = docs.getDocument('doc1', { includeComments: true });
    assert.equal(nested.comments[0].replies.length, 1);
    assert.equal(nested.comments[0].replies[0].postId, 'p-r');
    assert.deepEqual(
        nested.comments[0].ranges,
        [{ startIndex: 3, endIndex: 9, segmentId: undefined, tabId: 't.child' }],
    );
    assert.deepEqual(
        docs.getCommentRanges(nested, nested.comments[0]),
        [{ startIndex: 3, endIndex: 9, segmentId: undefined, tabId: 't.child' }],
    );
});

test('updateCommentPost, deleteCommentReply, deleteComment helpers encode requests and enforce capabilities', () => {
    reset();
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        commentUpdateState: 'ALL_SAVED',
        replies: [{}],
    }));
    docs.updateCommentPost(
        'https://docs.google.com/document/d/doc1/edit',
        'c-1',
        'p-head',
        'Edited first post',
        { requiredRevisionId: 'rev-1' },
    );
    assert.deepEqual(checks[0], { capability: 'submilli/google-docs.updateCommentPost', context: { documentId: 'doc1' } });
    assert.deepEqual(requests[0].body, {
        requests: [{ updateCommentPost: { commentId: 'c-1', postId: 'p-head', content: 'Edited first post' } }],
        writeControl: { requiredRevisionId: 'rev-1' },
    });

    reset();
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        commentUpdateState: 'ALL_SAVED',
        replies: [{}],
    }));
    docs.deleteCommentReply('doc1', 'c-1', 'p-reply', { targetRevisionId: 'rev-2' });
    assert.deepEqual(checks[0], { capability: 'submilli/google-docs.deleteCommentReply', context: { documentId: 'doc1' } });
    assert.deepEqual(requests[0].body, {
        requests: [{ deleteCommentReply: { commentId: 'c-1', postId: 'p-reply' } }],
        writeControl: { targetRevisionId: 'rev-2' },
    });

    reset();
    on('POST', 'documents/doc1:batchUpdate', reply(200, {
        documentId: 'doc1',
        commentUpdateState: 'ALL_SAVED',
        replies: [{}],
    }));
    docs.deleteComment('doc1', 'c-1', { requiredRevisionId: 'rev-3' });
    assert.deepEqual(checks[0], { capability: 'submilli/google-docs.deleteComment', context: { documentId: 'doc1' } });
    assert.deepEqual(requests[0].body, {
        requests: [{ deleteComment: { commentId: 'c-1' } }],
        writeControl: { requiredRevisionId: 'rev-3' },
    });

    // Revision-control conflict is rejected before any HTTP request
    reset();
    assert.throws(
        () => docs.deleteComment('doc1', 'c-1', { requiredRevisionId: 'rev-1', targetRevisionId: 'rev-2' }),
        (e) => e instanceof docs.DocsError && e.code === 'invalid_input',
    );
    assert.equal(requests.length, 0);

    // ALL_FAILED_UNKNOWN_REASON surfaces DocsError("comment_failed") across all three helpers
    for (const invoke of [
        () => docs.updateCommentPost('doc1', 'c-1', 'p-head', 'Edited'),
        () => docs.deleteCommentReply('doc1', 'c-1', 'p-reply'),
        () => docs.deleteComment('doc1', 'c-1'),
    ]) {
        reset();
        on('POST', 'documents/doc1:batchUpdate', reply(200, {
            documentId: 'doc1',
            commentUpdateState: 'ALL_FAILED_UNKNOWN_REASON',
            replies: [{}],
        }));
        assert.throws(invoke, (e) => e instanceof docs.DocsError && e.code === 'comment_failed');
    }

    // Unanchored, dangling anchorId, and empty-ranges anchor all leave comment.ranges undefined
    reset();
    on('GET', /^documents\/doc1\?/, reply(200, {
        documentId: 'doc1',
        title: 'Edge Anchors',
        commentsViewMode: 'COMMENTS_VIEW_MODE_INCLUDED',
        tabs: [
            {
                tabProperties: { tabId: 't.0', title: 'Main', index: 0, nestingLevel: 0 },
                documentTab: {
                    body: { content: [] },
                    commentAnchors: {
                        'kix.empty': { anchorId: 'kix.empty', ranges: [] },
                    },
                },
            },
        ],
        comments: [
            {
                commentId: 'c-unanchored',
                anchorId: '',
                plainTextQuote: '',
                status: 'OPEN',
                headPost: { postId: 'p-1', content: 'Drive comment', contentHtml: 'Drive comment', author: { displayName: 'A' } },
                replies: [],
            },
            {
                commentId: 'c-dangling',
                anchorId: 'kix.missing',
                plainTextQuote: '',
                status: 'OPEN',
                headPost: { postId: 'p-2', content: 'Dangling', contentHtml: 'Dangling', author: { displayName: 'A' } },
                replies: [],
            },
            {
                commentId: 'c-empty-ranges',
                anchorId: 'kix.empty',
                plainTextQuote: '',
                status: 'OPEN',
                headPost: { postId: 'p-3', content: 'Empty ranges', contentHtml: 'Empty ranges', author: { displayName: 'A' } },
                replies: [],
            },
        ],
    }));
    const edgeDoc = docs.getDocument('doc1', { includeComments: true });
    assert.equal(edgeDoc.comments[0].ranges, undefined);
    assert.equal(edgeDoc.comments[1].ranges, undefined);
    assert.equal(edgeDoc.comments[2].ranges, undefined);

    // Multi-tab anchor accumulation follows pre-order traversal and does not alias commentAnchors or sibling comments
    reset();
    on('GET', /^documents\/doc1\?/, reply(200, {
        documentId: 'doc1',
        title: 'Shared Multi-Tab Anchor',
        commentsViewMode: 'COMMENTS_VIEW_MODE_INCLUDED',
        tabs: [
            {
                tabProperties: { tabId: 't.0', title: 'Parent', index: 0, nestingLevel: 0 },
                documentTab: {
                    body: { content: [] },
                    commentAnchors: {
                        'kix.shared': { anchorId: 'kix.shared', ranges: [{ startIndex: 1, endIndex: 4 }] },
                    },
                },
                childTabs: [
                    {
                        tabProperties: { tabId: 't.child', title: 'Child', index: 0, nestingLevel: 1, parentTabId: 't.0' },
                        documentTab: {
                            body: { content: [] },
                            commentAnchors: {
                                'kix.shared': { anchorId: 'kix.shared', ranges: [{ startIndex: 10, endIndex: 15 }] },
                            },
                        },
                    },
                ],
            },
        ],
        comments: [
            {
                commentId: 'c-a',
                anchorId: 'kix.shared',
                plainTextQuote: 'a',
                status: 'OPEN',
                headPost: { postId: 'p-a', content: 'First', contentHtml: 'First', author: { displayName: 'A' } },
                replies: [],
            },
            {
                commentId: 'c-b',
                anchorId: 'kix.shared',
                plainTextQuote: 'b',
                status: 'OPEN',
                headPost: { postId: 'p-b', content: 'Second', contentHtml: 'Second', author: { displayName: 'B' } },
                replies: [],
            },
        ],
    }));
    const sharedDoc = docs.getDocument('doc1', { includeComments: true });
    const expectedSharedRanges = [
        { startIndex: 1, endIndex: 4, segmentId: undefined, tabId: 't.0' },
        { startIndex: 10, endIndex: 15, segmentId: undefined, tabId: 't.child' },
    ];
    assert.deepEqual(sharedDoc.comments[0].ranges, expectedSharedRanges);
    assert.deepEqual(sharedDoc.comments[1].ranges, expectedSharedRanges);
    assert.deepEqual(docs.getCommentRanges(sharedDoc, 'kix.shared'), expectedSharedRanges);
    sharedDoc.comments[0].ranges[0].endIndex = 999;
    assert.equal(sharedDoc.comments[1].ranges[0].endIndex, 4);
    assert.equal(sharedDoc.tabs[0].documentTab.commentAnchors.get('kix.shared').ranges[0].endIndex, 4);
});
