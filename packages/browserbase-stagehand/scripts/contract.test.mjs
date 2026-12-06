// Exercise @submilli/browserbase-stagehand operations against a mocked Submilli
// host without network access or credentials. Native `submilli build test`
// verifies Submilli WasmGC compatibility; this harness verifies HTTP retry
// behavior across read-only/idempotent vs. mutating Stagehand methods.
//
//   node --test packages/browserbase-stagehand/scripts/contract.test.mjs
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { stripTypeScriptTypes } from 'node:module';
import { test } from 'node:test';

let requests = [];
let checks = [];
let secretReads = 0;
let kvStore = new Map();
let finalizers = new Map();
let respond = () => reply(500, 'no handler');

function reset(handler) {
    requests = [];
    checks = [];
    secretReads = 0;
    kvStore = new Map();
    finalizers = new Map();
    respond = handler;
}

function reply(status, body, headers = {}) {
    const text = typeof body === 'string' ? body : JSON.stringify(body);
    const normalized = new Map();
    for (const [k, v] of Object.entries(headers)) {
        normalized.set(k.toLowerCase(), v);
    }
    return {
        ok: status >= 200 && status < 300,
        status,
        statusText: '',
        headers: normalized,
        body: text,
        url: '',
        json: () => JSON.parse(text),
    };
}

function send(method, url, body, headers) {
    const request = { method, url, body, headers };
    requests.push(request);
    return respond(request, requests.length);
}

globalThis.__stagehandHost = {
    get: (url, headers) => send('GET', url, undefined, headers),
    post: (url, body, headers) => send('POST', url, body, headers),
    secrets: {
        get: (name) => {
            secretReads += 1;
            return name === 'BROWSERBASE_API_KEY' ? 'bb_test_key' : undefined;
        },
    },
    check: (capability, context) => {
        checks.push({ capability, context: JSON.parse(JSON.stringify(context)) });
    },
    kv: {
        get: (key) => kvStore.get(key),
        set: (key, value) => { kvStore.set(key, value); },
        remove: (key) => { kvStore.delete(key); },
        registerFinalizer: (key, value) => { finalizers.set(key, value); },
        unregisterFinalizer: (key) => { finalizers.delete(key); },
    },
    getVariable: () => undefined,
    parse: (raw) => {
        const parsed = new URL(raw);
        return {
            protocol: parsed.protocol.replace(/:$/, ''),
            host: parsed.hostname.replace(/\.+$/, '').toLowerCase(),
            path: parsed.pathname || '/',
        };
    },
    encodeComponent: (value) => encodeURIComponent(value),
    exchange: () => {
        throw new Error('ws.exchange not mocked for this test');
    },
};

function toDataUrl(sourceText) {
    // Submilli allows typed catch clauses (`catch (e: Error)`); erase them for Node's type stripper.
    const normalized = sourceText
        .replace(/^import [\s\S]*?from "[^"]+";\n/gm, '')
        .replace(/^export \{[\s\S]*?\} from "[^"]+";\n/gm, '')
        .replace(/\bcatch\s*\(\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*:\s*[^)]+\)/g, 'catch ($1)');
    const js = stripTypeScriptTypes(normalized);
    return `data:text/javascript;base64,${Buffer.from(js).toString('base64')}`;
}

async function readSrc(name) {
    return readFile(new URL(`../src/${name}`, import.meta.url), 'utf8');
}

const internalMod = await import(toDataUrl(
    'const { parse } = globalThis.__stagehandHost;\n' +
    (await readSrc('internal.ts')),
));
globalThis.__stagehandInternal = internalMod;

const stagehandMod = await import(toDataUrl(
    `const { ${Object.keys(internalMod).join(', ')} } = globalThis.__stagehandInternal;\n` +
    (await readSrc('stagehand.ts')),
));
globalThis.__stagehandStagehand = stagehandMod;

const libMod = await import(toDataUrl(
    'const { get, post, secrets, check, kv, getVariable, encodeComponent, exchange } = globalThis.__stagehandHost;\n' +
    `const { ${Object.keys(internalMod).join(', ')} } = globalThis.__stagehandInternal;\n` +
    `const { ${Object.keys(stagehandMod).join(', ')} } = globalThis.__stagehandStagehand;\n` +
    (await readSrc('lib.ts')),
));

const { StagehandSession, finalizer } = libMod;
const { BrowserbaseError } = internalMod;

const EXTRACT_OK = { success: true, data: { result: { title: 'Dashboard' }, actionId: 'ex_1' } };
const OBSERVE_OK = { success: true, data: { result: [{ selector: '#save', description: 'Save', method: 'click', arguments: [] }] } };
const NAVIGATE_OK = { success: true, data: { url: 'https://example.com' } };
const END_OK = { success: true };
const LIVE_VIEW_OK = {
    debuggerUrl: 'https://www.browserbase.com/devtools/1',
    debuggerFullscreenUrl: 'https://www.browserbase.com/devtools-fullscreen/1',
    pages: [{
        id: 'p1',
        url: 'https://example.com',
        title: 'Example',
        faviconUrl: 'https://example.com/favicon.ico',
        debuggerUrl: 'https://www.browserbase.com/devtools/p1',
        debuggerFullscreenUrl: 'https://www.browserbase.com/devtools-fullscreen/p1',
    }],
};
const SESSION_RUNNING = {
    id: 'sess_1',
    createdAt: '2026-12-06T00:00:00Z',
    updatedAt: '2026-12-06T00:00:00Z',
    startedAt: '2026-12-06T00:00:00Z',
    expiresAt: '2026-12-06T01:00:00Z',
    status: 'RUNNING',
    proxyBytes: 0,
    keepAlive: false,
    region: 'us-west-2',
};

test('extract retries transient 502/503/504 and succeeds without re-reading secret or re-checking capability', () => {
    const queue = [
        reply(502, '<html>Bad Gateway</html>'),
        reply(503, 'Service Unavailable'),
        reply(200, EXTRACT_OK),
    ];
    reset(() => queue.shift());

    const result = new StagehandSession('sess_1').extract('read title');
    assert.deepEqual(result.data, { title: 'Dashboard' });
    assert.equal(requests.length, 3);
    assert.equal(secretReads, 1);
    assert.equal(checks.length, 1);
});

test('observe retries transient 504 and succeeds on retry', () => {
    const queue = [
        reply(504, 'Gateway Timeout'),
        reply(200, OBSERVE_OK),
    ];
    reset(() => queue.shift());

    const actions = new StagehandSession('sess_1').observe('find save button');
    assert.equal(actions.length, 1);
    assert.equal(actions[0].selector, '#save');
    assert.equal(requests.length, 2);
});

test('goto retries transient 502 and succeeds on retry', () => {
    const queue = [
        reply(502, 'Bad Gateway'),
        reply(200, NAVIGATE_OK),
    ];
    reset(() => queue.shift());

    new StagehandSession('sess_1').goto('https://example.com');
    assert.equal(requests.length, 2);
    assert.equal(requests[0].url, 'https://api.stagehand.browserbase.com/v1/sessions/sess_1/navigate');
});

test('liveView retries transient 502/503 and succeeds on retry', () => {
    const queue = [
        reply(502, 'Bad Gateway'),
        reply(503, 'Service Unavailable'),
        reply(200, LIVE_VIEW_OK),
    ];
    reset(() => queue.shift());

    const view = new StagehandSession('sess_1').liveView();
    assert.equal(view.pages.length, 1);
    assert.equal(requests.length, 3);
    assert.equal(requests[0].method, 'GET');
});

test('current() liveness check retries transient 502 and reuses the existing session', () => {
    const queue = [
        reply(502, 'Bad Gateway'),
        reply(200, SESSION_RUNNING),
    ];
    reset(() => queue.shift());
    kvStore.set('stagehand', { sessionId: 'sess_1', region: 'us-west-2' });

    const session = StagehandSession.current();
    assert.equal(session.sessionId, 'sess_1');
    assert.equal(requests.length, 2);
    assert.equal(requests[0].url, 'https://api.browserbase.com/v1/sessions/sess_1');
});

test('end() and finalizer() retry transient 502/504 and succeed on 200 or 404', () => {
    const endQueue = [
        reply(502, 'Bad Gateway'),
        reply(200, END_OK),
    ];
    reset(() => endQueue.shift());
    new StagehandSession('sess_1').end();
    assert.equal(requests.length, 2);

    const finQueue = [
        reply(504, 'Gateway Timeout'),
        reply(404, 'Not Found'),
    ];
    reset(() => finQueue.shift());
    finalizer('sess_1', { id: 'sess_1', region: 'us-west-2' });
    assert.equal(requests.length, 2);
});

test('exhausting max retries throws BrowserbaseError with final status after 3 attempts', () => {
    const queue = [
        reply(502, 'Bad Gateway'),
        reply(503, 'Service Unavailable'),
        reply(504, 'Gateway Timeout'),
        reply(200, EXTRACT_OK),
    ];
    reset(() => queue.shift());

    assert.throws(
        () => new StagehandSession('sess_1').extract('read title'),
        (error) => error instanceof BrowserbaseError && error.code === 'http_error' && error.status === 504,
    );
    assert.equal(requests.length, 3);
});

test('mutating act(), replay(), and open() NEVER retry on 502/503/504', () => {
    for (const status of [502, 503, 504]) {
        reset(() => reply(status, 'transient error'));
        assert.throws(
            () => new StagehandSession('sess_1').act('click Save'),
            (error) => error instanceof BrowserbaseError && error.code === 'http_error' && error.status === status,
        );
        assert.equal(requests.length, 1, `act() must not retry on HTTP ${status}`);

        reset(() => reply(status, 'transient error'));
        assert.throws(
            () => new StagehandSession('sess_1').replay({
                selector: '#save',
                description: 'Save',
                method: 'click',
                arguments: [],
                backendNodeId: null,
            }),
            (error) => error instanceof BrowserbaseError && error.code === 'http_error' && error.status === status,
        );
        assert.equal(requests.length, 1, `replay() must not retry on HTTP ${status}`);

        reset(() => reply(status, 'transient error'));
        assert.throws(
            () => StagehandSession.open(),
            (error) => error instanceof BrowserbaseError && error.code === 'http_error' && error.status === status,
        );
        assert.equal(requests.length, 1, `open() must not retry on HTTP ${status}`);
    }
});

test('non-retryable 4xx (including 429) and 500 never retry on read-only calls', () => {
    const cases = [
        { status: 400, code: 'invalid_request' },
        { status: 401, code: 'unauthorized' },
        { status: 402, code: 'quota_exceeded' },
        { status: 403, code: 'forbidden' },
        { status: 404, code: 'not_found' },
        { status: 409, code: 'conflict' },
        { status: 422, code: 'invalid_request' },
        { status: 429, code: 'rate_limited' },
        { status: 500, code: 'http_error' },
    ];
    for (const { status, code } of cases) {
        reset(() => reply(status, 'err', status === 429 ? { 'retry-after': '15' } : {}));
        assert.throws(
            () => new StagehandSession('sess_1').extract('read title'),
            (error) => error instanceof BrowserbaseError && error.code === code && error.status === status,
        );
        assert.equal(requests.length, 1, `extract() must not retry on HTTP ${status}`);

        reset(() => reply(status, 'err'));
        assert.throws(
            () => new StagehandSession('sess_1').liveView(),
            (error) => error instanceof BrowserbaseError && error.code === code && error.status === status,
        );
        assert.equal(requests.length, 1, `liveView() must not retry on HTTP ${status}`);
    }
});

test('transient 502/503/504 stops immediately when Retry-After requests a positive wait, and retries on Retry-After: 0', () => {
    reset(() => reply(503, 'Service Unavailable', { 'Retry-After': '10' }));
    assert.throws(
        () => new StagehandSession('sess_1').extract('read title'),
        (error) => error instanceof BrowserbaseError && error.code === 'http_error' && error.status === 503 && error.retryAfter === '10',
    );
    assert.equal(requests.length, 1);

    reset(() => reply(503, 'Service Unavailable', { 'Retry-After': 'Wed, 21 Oct 2026 07:28:00 GMT' }));
    assert.throws(
        () => new StagehandSession('sess_1').observe('find button'),
        (error) => error instanceof BrowserbaseError && error.status === 503 && error.retryAfter === 'Wed, 21 Oct 2026 07:28:00 GMT',
    );
    assert.equal(requests.length, 1);

    const zeroQueue = [
        reply(503, 'Service Unavailable', { 'Retry-After': '0' }),
        reply(200, EXTRACT_OK),
    ];
    reset(() => zeroQueue.shift());
    const result = new StagehandSession('sess_1').extract('read title');
    assert.deepEqual(result.data, { title: 'Dashboard' });
    assert.equal(requests.length, 2);
});
