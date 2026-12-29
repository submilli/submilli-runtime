import assert from 'node:assert/strict';
import { test } from 'node:test';
import { contractHost, loadPackage } from '../../../scripts/package-contract-host.mjs';
const host = contractHost();
const gmail = await loadPackage(new URL('../src/lib.ts', import.meta.url), host);
function draft(headers) { host.response(() => ({ data: { message: { payload: { headers } } } })); }

test('attachment reads translate size failures and preserve other errors', async () => {
    const originalTemporal = globalThis.Temporal;
    globalThis.Temporal = { Now: { instant: () => ({ epochMilliseconds: 0 }) } };
    try {
        for (const failure of [new RangeError('file exceeds fs.maxReadSize()'), new Error('Capability denied')]) {
            const readHost = contractHost();
            readHost.read = () => { throw failure; };
            const reader = await loadPackage(new URL('../src/lib.ts', import.meta.url), readHost);
            assert.throws(() => reader.sendEmail({
                to: ['dana@example.com'], subject: 'report', text: '', attachments: [{ path: '/report.txt' }],
            }), (error) => failure instanceof RangeError
                ? error instanceof reader.GmailError && error.code === 'attachment_unreadable'
                : error === failure);
            assert.equal(readHost.requests.length, 0);
        }
    } finally {
        if (originalTemporal === undefined) delete globalThis.Temporal;
        else globalThis.Temporal = originalTemporal;
    }
});

test('stored From and every recipient are checked before sending a draft', () => {
    host.reset(); draft([{ name: 'From', value: 'Alias <BLOCKED@Example.Com.>' }, { name: 'To', value: 'allowed@example.com' }, { name: 'Bcc', value: 'hidden@example.com' }]);
    host.denial((cap, context) => cap.endsWith('sendDraft') && context.from === 'blocked@example.com');
    assert.throws(() => gmail.sendDraft('draft-id'), /Capability denied/);
    assert.deepEqual(host.checks.at(-1), { capability: 'submilli/gmail.sendDraft', context: { recipients: ['allowed@example.com', 'hidden@example.com'], from: 'blocked@example.com' } });
    assert.equal(host.requests.length, 1); assert.equal(host.requests[0].method, 'get');
    assert.equal(new URL(host.requests[0].url).searchParams.get('format'), 'metadata');
});

test('missing From is explicit null; ambiguous or injected headers cannot send', () => {
    host.reset(); draft([{ name: 'To', value: 'allowed@example.com' }]);
    host.denial(() => true);
    assert.throws(() => gmail.sendDraft('id'), /Capability denied/);
    assert.equal(host.checks[0].context.from, null);
    for (const headers of [
        [{ name: 'From', value: 'a@example.com, b@example.com' }],
        [{ name: 'From', value: 'a@example.com' }, { name: 'fRoM', value: 'b@example.com' }],
        [{ name: 'From', value: 'a@example.com\r\nBcc: b@example.com' }],
        [{ name: 'From', value: '' }],
    ]) {
        host.reset(); draft(headers);
        assert.throws(() => gmail.sendDraft('id'), gmail.GmailError);
        assert.equal(host.requests.length, 1); assert.equal(host.checks.length, 0);
    }
    host.reset(); host.response(() => ({ status: 404, data: {} }));
    assert.throws(() => gmail.sendDraft('missing'), (e) => e.code === 'not_found');
    assert.equal(host.checks.length, 0);
});

test('allowed alias sends the same stored draft ID after its check', () => {
    host.reset(); host.response(({ method }) => ({ data: method === 'get' ? { message: { payload: { headers: [{ name: 'From', value: 'Alias <alias@example.com>' }] } } } : { id: 'sent' } }));
    assert.equal(gmail.sendDraft('stored').id, 'sent');
    assert.equal(host.checks[0].context.from, 'alias@example.com');
    assert.deepEqual(host.requests[1].body, { id: 'stored' });
});

function batchResponse(boundary, parts, newline = '\r\n', preamble = '', epilogue = '') {
    const chunks = [];
    if (preamble) chunks.push(preamble + newline);
    for (const part of parts) {
        chunks.push('--' + boundary + newline);
        chunks.push('Content-Type: application/http' + newline);
        if (part.contentId !== undefined) chunks.push('Content-ID: ' + part.contentId + newline);
        chunks.push(newline);
        chunks.push((part.statusLine ?? 'HTTP/1.1 200 OK') + newline);
        chunks.push('Content-Type: application/json; charset=UTF-8' + newline);
        chunks.push(newline);
        if (part.body !== undefined) {
            chunks.push(typeof part.body === 'string' ? part.body : JSON.stringify(part.body));
            chunks.push(newline);
        }
    }
    chunks.push('--' + boundary + '--' + newline);
    if (epilogue) chunks.push(epilogue);
    return chunks.join('');
}

test('searchThreads and triage fetch decoded subjects in one metadata batch', () => {
    host.reset();
    host.response((req) => {
        if (req.method === 'get') {
            return {
                data: {
                    threads: [
                        { id: 't1', snippet: 'First snippet', historyId: '10' },
                        { id: 't2', snippet: 'Second snippet', historyId: '20' },
                        { id: 't3', snippet: 'Third snippet', historyId: '30' },
                        { id: 't1', snippet: 'Duplicate ref', historyId: '10' },
                    ],
                    nextPageToken: 'next-1',
                },
            };
        }
        return {
            headers: { 'content-type': 'multipart/mixed; note="a;boundary=fake"; boundary="batch;resp_1"; charset=UTF-8' },
            body: batchResponse(
                'batch;resp_1',
                [
                    // Out-of-order response with non-ASCII prefix (`ß` expands on toUpperCase),
                    // lowercase charset/encoding, multi-byte Q-encoding (`%` preserved), and adjacent encoded-words.
                    {
                        contentId: '<response-item-2>',
                        body: {
                            id: 't3',
                            messages: [{
                                payload: {
                                    headers: [{
                                        name: 'subject',
                                        value: 'Straße =?utf-8?q?50%_off_=E2=9C=93_?= =?UTF-8?B?8J+OiQ==?=',
                                    }],
                                },
                            }],
                        },
                    },
                    // First message has no Subject; falls back to second message's LF-only folded Subject.
                    {
                        contentId: '<response-item-1>',
                        body: {
                            id: 't2',
                            messages: [
                                { payload: { headers: [] } },
                                { payload: { headers: [{ name: 'Subject', value: 'Quarterly\n review' }] } },
                            ],
                        },
                    },
                    // Matches via `response-<item-0>` Content-ID when JSON omits `id`.
                    {
                        contentId: 'response-<item-0>',
                        body: {
                            messages: [{ payload: { headers: [{ name: 'Subject', value: 'Welcome' }] } }],
                        },
                    },
                ],
                '\r\n',
                'ignored preamble',
                'ignored epilogue',
            ),
        };
    });

    const page = gmail.searchThreads('is:unread', { limit: 4 });
    assert.equal(host.requests.length, 2);
    assert.equal(host.requests[0].method, 'get');
    assert.equal(host.requests[1].method, 'post');
    assert.equal(host.requests[1].url, 'https://gmail.googleapis.com/batch/gmail/v1');
    const contentType = host.requests[1].headers.get('Content-Type');
    assert.match(contentType, /^multipart\/mixed; boundary=submilli_batch/);
    const subRequests = [...host.requests[1].body.matchAll(/GET \/gmail\/v1\/users\/me\/threads\/([^?]+)\?/g)].map((m) => m[1]);
    assert.deepEqual(subRequests, ['t1', 't2', 't3']);
    assert.match(host.requests[1].body, /GET \/gmail\/v1\/users\/me\/threads\/t1\?format=metadata&metadataHeaders=Subject&fields=/);
    assert.equal(page.nextPageToken, 'next-1');
    assert.deepEqual(page.items, [
        { id: 't1', subject: 'Welcome', snippet: 'First snippet', historyId: '10' },
        { id: 't2', subject: 'Quarterly review', snippet: 'Second snippet', historyId: '20' },
        { id: 't3', subject: 'Straße 50% off ✓ 🎉', snippet: 'Third snippet', historyId: '30' },
        { id: 't1', subject: 'Welcome', snippet: 'Duplicate ref', historyId: '10' },
    ]);

    host.reset();
    const triaged = gmail.triage({ limit: 4 });
    assert.equal(triaged.threads[0].subject, 'Welcome');
    assert.equal(triaged.threads[2].subject, 'Straße 50% off ✓ 🎉');
    assert.equal(triaged.nextPageToken, 'next-1');
});

test('searchThreads skips batching when no threads match', () => {
    for (const data of [{}, { threads: [] }]) {
        host.reset();
        host.response(() => ({ data }));
        const empty = gmail.searchThreads('from:nobody@example.com');
        assert.deepEqual(empty, { items: [], nextPageToken: '' });
        assert.equal(host.requests.length, 1);
    }
});

test('searchThreads chunks across exact 20-thread batch boundaries', () => {
    for (const [count, expectedSizes] of [[20, [20]], [21, [20, 1]], [55, [20, 20, 15]]]) {
        host.reset();
        const threads = Array.from({ length: count }, (_, i) => ({
            id: i === 0 ? 'submilli_batch_0' : `t${i}`,
            snippet: `s${i}`,
            historyId: String(i),
        }));
        const batchSizes = [];
        host.response((req) => {
            if (req.method === 'get') return { data: { threads } };
            const requested = [...req.body.matchAll(/GET \/gmail\/v1\/users\/me\/threads\/([^?]+)\?/g)].map((m) => m[1]);
            batchSizes.push(requested.length);
            if (requested.includes('submilli_batch_0')) {
                assert.equal(req.headers.get('Content-Type'), 'multipart/mixed; boundary=submilli_batch_x');
            }
            return {
                headers: { 'content-type': 'multipart/mixed; boundary=chunk_b' },
                body: batchResponse(
                    'chunk_b',
                    requested.map((id, idx) => ({
                        contentId: `<response-item-${idx}>`,
                        body: { id, messages: [{ payload: { headers: [{ name: 'Subject', value: `Subj ${id}` }] } }] },
                    })),
                    '\n',
                ),
            };
        });

        const page = gmail.searchThreads('in:inbox', { limit: 100 });
        assert.deepEqual(batchSizes, expectedSizes);
        assert.equal(page.items.length, count);
        assert.equal(page.items[0].subject, 'Subj submilli_batch_0');
        assert.equal(page.items[count - 1].subject, `Subj t${count - 1}`);
    }
});

test('searchThreads preserves malformed RFC 2047 subjects and whitespace without throwing', async () => {
    // Emulate Submilli's `decodeComponent` (which passes invalid `%HH` through literally instead of throwing).
    const submilliHost = contractHost();
    submilliHost.decodeComponent = (s) => s.replace(/(?:%[0-9A-Fa-f]{2})+/g, (m) => decodeURIComponent(m));
    const submilliGmail = await loadPackage(new URL('../src/lib.ts', import.meta.url), submilliHost);

    const cases = [
        ['=?UTF-8?B?!!!?= =?UTF-8?Q?=ZZ?=', '=?UTF-8?B?!!!?= =?UTF-8?Q?=ZZ?='],
        ['=?UTF-8?Q?Hello?= =?UTF-8?B?!!!?=', 'Hello =?UTF-8?B?!!!?='],
        ['=?UTF-8?Q?unclosed =?UTF-8?Q?hello?=', '=?UTF-8?Q?unclosed hello'],
        ['=?UTF-8?B?SGVs bG8=?=', '=?UTF-8?B?SGVs bG8=?='],
        ['=?UTF-8?Q?foo=bar?=', '=?UTF-8?Q?foo=bar?='],
        ['=?UTF-8?Q?foo=2?=', '=?UTF-8?Q?foo=2?='],
        ['=?UTF-8?Q?=E2=9C=93?=', '✓'],
        ['=?UTF-8?B?4pyT?= =?UTF-8?B?/2E=?=', '✓ =?UTF-8?B?/2E=?='],
        ['=?UTF-8?B?77u/4pyT?=', '✓'],
        ['=?ISO-8859-1?Q?caf=E9?=', '=?ISO-8859-1?Q?caf=E9?='],
        ['=?UTF-8?Q?unclosed', '=?UTF-8?Q?unclosed'],
    ];
    submilliHost.response((req) => {
        if (req.method === 'get') {
            return { data: { threads: cases.map((_, i) => ({ id: `t${i}` })) } };
        }
        return {
            headers: { 'content-type': 'multipart/mixed; boundary=b_hdr' },
            body: batchResponse(
                'b_hdr',
                cases.map(([raw], i) => ({
                    contentId: `<response-item-${i}>`,
                    body: { id: `t${i}`, messages: [{ payload: { headers: [{ name: 'Subject', value: raw }] } }] },
                })),
            ),
        };
    });

    const page = submilliGmail.searchThreads('in:inbox');
    for (let i = 0; i < cases.length; i += 1) {
        assert.equal(page.items[i].subject, cases[i][1], `case ${i}: ${cases[i][0]}`);
    }
});

test('searchThreads handles empty-body 404s, non-404 errors, and malformed or partial batch responses', () => {
    // Empty-body 404 immediately before the closing boundary leaves that thread's subject empty.
    host.reset();
    host.response((req) => {
        if (req.method === 'get') return { data: { threads: [{ id: 'gone' }, { id: 'ok' }] } };
        return {
            headers: { 'content-type': 'multipart/mixed; boundary=b_404' },
            body: batchResponse('b_404', [
                { contentId: '<response-item-0>', statusLine: 'HTTP/1.1 404 Not Found', body: undefined },
                { contentId: '<response-item-1>', body: { id: 'ok', messages: [{ payload: { headers: [{ name: 'Subject', value: 'Still here' }] } }] } },
            ]),
        };
    });
    const page = gmail.searchThreads('in:inbox');
    assert.deepEqual(page.items.map((t) => [t.id, t.subject]), [['gone', ''], ['ok', 'Still here']]);

    // Inner 429 JSON error surfaces Google's reason and status.
    host.reset();
    host.response((req) => {
        if (req.method === 'get') return { data: { threads: [{ id: 't1' }] } };
        return {
            headers: { 'content-type': 'multipart/mixed; boundary=b_err' },
            body: batchResponse('b_err', [{
                contentId: '<response-item-0>',
                statusLine: 'HTTP/1.1 429 Too Many Requests',
                body: { error: { message: 'Quota exceeded', errors: [{ reason: 'rateLimitExceeded' }] } },
            }]),
        };
    });
    assert.throws(
        () => gmail.searchThreads('in:inbox'),
        (e) => e instanceof gmail.GmailError && e.code === 'rateLimitExceeded' && e.status === 429 && e.message === 'Quota exceeded',
    );

    // Empty-body inner 502 error surfaces HTTP 502 instead of invalid_batch_response.
    host.reset();
    host.response((req) => {
        if (req.method === 'get') return { data: { threads: [{ id: 't1' }] } };
        return {
            headers: { 'content-type': 'multipart/mixed; boundary=b_502' },
            body: batchResponse('b_502', [{
                contentId: '<response-item-0>',
                statusLine: 'HTTP/1.1 502 Bad Gateway',
                body: undefined,
            }]),
        };
    });
    assert.throws(
        () => gmail.searchThreads('in:inbox'),
        (e) => e instanceof gmail.GmailError && e.code === 'http_error' && e.status === 502,
    );

    // Outer non-2xx batch failure propagates as GmailError.
    host.reset();
    host.response((req) => (req.method === 'get'
        ? { data: { threads: [{ id: 't1' }] } }
        : { status: 503, statusText: 'Service Unavailable', data: { error: { status: 'UNAVAILABLE', message: 'Try again' } } }));
    assert.throws(
        () => gmail.searchThreads('in:inbox'),
        (e) => e instanceof gmail.GmailError && e.code === 'UNAVAILABLE' && e.status === 503,
    );

    // Malformed, truncated, unattributable, or partial batch responses throw `invalid_batch_response`.
    const invalidBatches = [
        { threads: [{ id: 't1' }], headers: { 'content-type': 'application/json' }, body: '{}' },
        { threads: [{ id: 't1' }], headers: { 'content-type': 'multipart/mixed; boundary=b' }, body: '--b--\r\n' },
        { threads: [{ id: 't1' }], headers: { 'content-type': 'multipart/mixed; boundary=b' }, body: '--b\r\nContent-Type: application/http\r\n\r\nHTTP/1.1 200 OK\r\n\r\n{"id":"t1"}\r\n' },
        { threads: [{ id: 't1' }], headers: { 'content-type': 'multipart/mixed; boundary=b' }, body: batchResponse('b', [{ contentId: '<response-item-0>', body: '{not json' }]) },
        { threads: [{ id: 't1' }], headers: { 'content-type': 'multipart/mixed; boundary=b' }, body: batchResponse('b', [{ body: { messages: [] } }]) },
        { threads: [{ id: 't1' }], headers: { 'content-type': 'multipart/mixed; boundary=b' }, body: batchResponse('b', [{ contentId: '<response-item-0>', body: { id: 'wrong', messages: [] } }]) },
        { threads: [{ id: 't1' }, { id: 't2' }], headers: { 'content-type': 'multipart/mixed; boundary=b' }, body: batchResponse('b', [{ contentId: '<response-item-0>', body: { id: 't1', messages: [] } }]) },
        {
            threads: [{ id: 't1' }, { id: 't2' }],
            headers: { 'content-type': 'multipart/mixed; boundary=b' },
            body: batchResponse('b', [
                { contentId: '<response-item-0>', body: { id: 't1', messages: [] } },
                { contentId: '<response-item-0>', body: { id: 't1', messages: [] } },
                { contentId: '<response-item-1>', body: { id: 't2', messages: [] } },
            ]),
        },
    ];
    for (const scenario of invalidBatches) {
        host.reset();
        host.response((req) => (req.method === 'get'
            ? { data: { threads: scenario.threads } }
            : { headers: scenario.headers, body: scenario.body }));
        assert.throws(
            () => gmail.searchThreads('in:inbox'),
            (e) => e instanceof gmail.GmailError && e.code === 'invalid_batch_response',
        );
    }
});

test('deleteDraft checks capability and sends HTTP DELETE, treating 404 as already deleted', () => {
    host.reset();
    host.response(() => ({ status: 204, data: {} }));
    gmail.deleteDraft('draft/1');
    assert.deepEqual(host.checks[0], { capability: 'submilli/gmail.deleteDraft', context: {} });
    assert.equal(host.requests.length, 1);
    assert.equal(host.requests[0].method, 'delete');
    assert.equal(new URL(host.requests[0].url).pathname, '/gmail/v1/users/me/drafts/draft%2F1');

    host.reset();
    host.response(() => ({ status: 404, data: {} }));
    gmail.deleteDraft('missing');
    assert.equal(host.requests.length, 1);
    assert.equal(host.requests[0].method, 'delete');
});
