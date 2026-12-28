import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import type { AddressInfo } from 'node:net';
import { after, before, test } from 'node:test';
import { DocsIndex, htmlPathFor, loadCorpus, parseIndex, slugify, splitSections, type Fetcher } from '../src/docs.ts';
import { Corpus, createDocsServer, SERVER_VERSION, TOOLS, type ToolCallEvent } from '../src/server.ts';

const ORIGIN = 'https://docs.example';

const FILES: Record<string, string> = {
	'/docs/llms.txt': [
		'# Submilli documentation',
		'',
		'## Submilli Agents',
		'',
		'- [What is Submilli Agents?](https://docs.example/docs/index.md): Overview of hosted agents.',
		'- [Agent setup and troubleshooting](https://docs.example/docs/agents/quickstart.md): Fix sign-in problems.',
		'- [Elsewhere](https://evil.example/docs/steal.md): Must be ignored.',
		'',
		'## Submilli Runtime',
		'',
		'- [Durable execution \\[beta\\]](https://submilli.ai/docs/runtime/durable.md): Resume runs after a restart.',
	].join('\n'),
	'/docs/index.md': '# What is Submilli Agents?\n\nSource: https://docs.example/docs/index.md\n\nSubmilli Agents runs agents on your business systems.\n\n## Get access and sign in\n\nRequest a workspace or self-host the runtime.\n',
	'/docs/agents/quickstart.md': [
		'# Agent setup and troubleshooting',
		'',
		'Source: https://docs.example/docs/agents/quickstart.md',
		'',
		'Check your access.',
		'',
		'## Sign in to your workspace',
		'',
		'Select Sign in with Google or Sign in with Microsoft.',
		'',
		'```md',
		'## Not a heading inside a fence',
		'```',
		'',
		'## Troubleshoot setup',
		'',
		'A table of fixes.',
		'',
		'### Sign-in returns not_a_user',
		'',
		'Check the invited email address.',
		'',
		'## Pause scheduled learning',
		'',
		'Turn off learning.',
	].join('\n'),
	'/docs/runtime/durable.md': '# Durable execution [beta]\n\nSource: https://submilli.ai/docs/runtime/durable.md\n\nFinished steps are not repeated after a server restart.\n',
};

function fetcherFor(files: Record<string, string>, calls: string[] = []): Fetcher {
	return async (url) => {
		const { origin, pathname } = new URL(url);
		if (origin !== ORIGIN) throw new Error(`unexpected fetch of ${url}`);
		calls.push(pathname);
		const body = files[pathname];
		return body === undefined ? new Response('missing', { status: 404 }) : new Response(body);
	};
}

const fakeFetch = fetcherFor(FILES);

async function loadIndex(): Promise<DocsIndex> {
	return new DocsIndex(await loadCorpus(ORIGIN, fakeFetch), ORIGIN);
}

test('parseIndex keeps docs links on the docs or canonical origin and assigns products', () => {
	const entries = parseIndex(FILES['/docs/llms.txt'], new URL(ORIGIN));
	assert.deepEqual(
		entries.map((entry) => [entry.markdownPath, entry.product, entry.title]),
		[
			['/docs/index.md', 'agents', 'What is Submilli Agents?'],
			['/docs/agents/quickstart.md', 'agents', 'Agent setup and troubleshooting'],
			['/docs/runtime/durable.md', 'runtime', 'Durable execution [beta]'],
		],
	);
});

test('parseIndex handles escaped labels and runs in linear time on backslash runs', () => {
	const base = new URL(ORIGIN);
	const [entry] = parseIndex('- [A \\[b\\] \\\\ c](https://docs.example/docs/a.md): D', base);
	assert.equal(entry.title, 'A [b] \\ c');
	const started = performance.now();
	// The earlier pattern took seconds here: each backslash could start an escape or stand alone.
	assert.deepEqual(parseIndex(`- [${'\\'.repeat(48)}](`, base), []);
	assert.deepEqual(parseIndex(`- [${'\\'.repeat(50_001)}](https://docs.example/docs/a.md)`, base), []);
	assert.ok(performance.now() - started < 500, 'no catastrophic backtracking');
});

test('htmlPathFor maps Markdown exports to page URLs', () => {
	assert.equal(htmlPathFor('/docs/index.md'), '/docs/');
	assert.equal(htmlPathFor('/docs/agents/reference/api.md'), '/docs/agents/reference/api/');
});

test('slugify matches heading anchors used by the docs site', () => {
	assert.equal(slugify('Sign-in returns not_a_user'), 'sign-in-returns-not_a_user');
	assert.equal(slugify('Enterprise onboarding ($5,000/month minimum)'), 'enterprise-onboarding-5000month-minimum');
	assert.equal(slugify('You can sign in but can’t create an agent'), 'you-can-sign-in-but-cant-create-an-agent');
	assert.equal(slugify('Use `submilli` in [CI](https://x.example)'), 'use-submilli-in-ci');
});

test('splitSections ignores headings in code fences and drops export metadata', () => {
	const sections = splitSections(FILES['/docs/agents/quickstart.md'], 'Agent setup and troubleshooting');
	assert.deepEqual(
		sections.map((section) => [section.anchor, section.depth]),
		[
			['', 1],
			['sign-in-to-your-workspace', 2],
			['troubleshoot-setup', 2],
			['sign-in-returns-not_a_user', 3],
			['pause-scheduled-learning', 2],
		],
	);
	assert.equal(sections[0].text, 'Check your access.');
	assert.match(sections[1].text, /Not a heading inside a fence/);
});

test('splitSections keeps fenced comments in the introduction', () => {
	const [intro] = splitSections('# T\n\nSource: x\n\n```sh\n# install the cli\n```\n', 'T');
	assert.match(intro.text, /# install the cli/);
});

test('splitSections only closes a fence with a bare matching fence', () => {
	const markdown = '# T\n\n````md\n```js\n## inside\n```\n````\n\n## After\n\nText.';
	assert.deepEqual(splitSections(markdown, 'T').map((section) => section.heading), ['T', 'After']);
	const tilde = '# T\n\n~~~\n```\n## inside\n~~~\n\n## After\n';
	assert.deepEqual(splitSections(tilde, 'T').map((section) => section.heading), ['T', 'After']);
});

test('splitSections follows CommonMark fence indentation and info strings', () => {
	const headings = (markdown: string) => splitSections(markdown, 'T').map((section) => section.heading);
	assert.deepEqual(headings('# T\n\n1. Step\n   ```sh\n## inside\n   ```\n\n## After\n'), ['T', 'After']);
	assert.deepEqual(headings('# T\n\n    ```\n\n## Real\n'), ['T', 'Real'], 'four spaces is indented code, not a fence');
	assert.deepEqual(headings('# T\n\n```js `x`\n\n## Real\n'), ['T', 'Real'], 'a backtick in the info string is not a fence');
	assert.deepEqual(headings('# T\r\n\r\nSource: x\r\n\r\nIntro.\r\n\r\n## After\r\n'), ['T', 'After']);
	assert.equal(splitSections('# T\r\n\r\nSource: x\r\n\r\nIntro.\r\n', 'T')[0].text, 'Intro.');
});

test('splitSections numbers duplicate anchors like github-slugger', () => {
	const sections = splitSections('# T\n\n## Foo\n\na\n\n## Foo-1\n\nb\n\n## Foo\n\nc', 'T');
	assert.deepEqual(sections.map((section) => section.anchor), ['foo', 'foo-1', 'foo-2']);
});

test('search ranks matching sections and filters by product', async () => {
	const index = await loadIndex();
	const [first] = index.search('sign in Microsoft', { limit: 5 });
	assert.equal(first.section.anchor, 'sign-in-to-your-workspace');
	assert.equal(index.search('restart', { product: 'agents', limit: 5 }).length, 0);
	assert.equal(index.search('restart', { product: 'runtime', limit: 5 })[0].chapter.markdownPath, '/docs/runtime/durable.md');
	assert.deepEqual(index.search('  ', { limit: 5 }), []);
	assert.deepEqual(index.search('a b c', { limit: 5 }), []);
});

test('find accepts URLs, paths and slugs, with anchors', async () => {
	const index = await loadIndex();
	for (const reference of [
		'https://docs.example/docs/agents/quickstart/',
		'https://submilli.ai/docs/agents/quickstart.md',
		'/docs/agents/quickstart',
		'agents/quickstart',
		'agents/quickstart?x=1',
	]) {
		assert.equal(index.find(reference)?.chapter.markdownPath, '/docs/agents/quickstart.md', reference);
	}
	for (const reference of ['/docs/', '/', '#', 'index', '/docs/index', 'https://submilli.ai', 'https://submilli.ai/docs']) {
		assert.equal(index.find(reference)?.chapter.markdownPath, '/docs/index.md', reference);
	}
	assert.equal(index.find('agents/quickstart#Troubleshoot-Setup')?.anchor, 'troubleshoot-setup');
	assert.equal(index.find('agents/quickstart#%ZZ')?.anchor, '%zz');
	assert.equal(index.find('agents/missing'), undefined);
	assert.equal(index.find('https://evil.example/docs/agents/quickstart'), undefined);
	assert.equal(index.find('https://submilli.ai/agents/quickstart'), undefined, 'a site page outside /docs');
	assert.equal(index.find('docs-agents/quickstart'), undefined);
	assert.equal(index.find(''), undefined);
});

test('loadCorpus skips a chapter that fails and fails only when none load', async () => {
	const skipped: string[] = [];
	const files = { ...FILES };
	delete files['/docs/runtime/durable.md'];
	const chapters = await loadCorpus(ORIGIN, fetcherFor(files), (path) => skipped.push(path));
	assert.equal(chapters.length, 2);
	assert.deepEqual(skipped, ['/docs/runtime/durable.md']);

	await assert.rejects(loadCorpus(ORIGIN, fetcherFor({ '/docs/llms.txt': FILES['/docs/llms.txt'] })), /No documentation chapter/);
	await assert.rejects(loadCorpus(ORIGIN, fetcherFor({})), /404/);
});

test('a failed refresh keeps the last corpus and waits a full interval to retry', async (t) => {
	t.mock.timers.enable({ apis: ['Date'] });
	let failing = false;
	const calls: string[] = [];
	const inner = fetcherFor(FILES, calls);
	const fetcher: Fetcher = async (url, init) => {
		if (!failing) return inner(url, init);
		calls.push(new URL(url).pathname);
		return new Response('down', { status: 503 });
	};
	const corpus = new Corpus({ origin: ORIGIN, fetcher, refreshMs: 1000 });

	const first = await corpus.get();
	failing = true;
	t.mock.timers.tick(1001);
	assert.equal(await corpus.get(), first, 'stale corpus served while refreshing');
	await new Promise((resolve) => setImmediate(resolve));
	const fetchesAfterFailedRefresh = calls.length;
	assert.equal(calls.at(-1), '/docs/llms.txt', 'the refresh was attempted');
	for (let i = 0; i < 3; i++) assert.equal(await corpus.get(), first);
	await new Promise((resolve) => setImmediate(resolve));
	assert.equal(calls.length, fetchesAfterFailedRefresh, 'no reload before the next interval');

	failing = false;
	t.mock.timers.tick(1001);
	await corpus.get();
	await new Promise((resolve) => setTimeout(resolve, 0));
	assert.notEqual(await corpus.get(), first, 'a new corpus after the next interval');
});

test('a failed first load is retried by the next request', async () => {
	let failing = true;
	const inner = fetcherFor(FILES);
	const fetcher: Fetcher = async (url, init) => (failing ? new Response('down', { status: 503 }) : inner(url, init));
	const corpus = new Corpus({ origin: ORIGIN, fetcher, refreshMs: 60_000 });
	await assert.rejects(corpus.get(), /503/);
	failing = false;
	assert.equal((await corpus.get()).chapters.length, 3);
});

test('the reported server version matches package.json', () => {
	const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8'));
	const registry = JSON.parse(readFileSync(new URL('../server.json', import.meta.url), 'utf8'));
	assert.equal(SERVER_VERSION, pkg.version);
	assert.equal(registry.version, pkg.version);
});

let baseUrl: string;
const events: ToolCallEvent[] = [];
const { server } = createDocsServer({
	origin: ORIGIN,
	mcpPath: '/docs/mcp',
	refreshMs: 60_000,
	fetcher: fakeFetch,
	onToolCall: (event) => events.push(event),
});

before(async () => {
	await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
	baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
});
after(() => new Promise<void>((resolve) => server.close(() => resolve())));

async function rpc(body: unknown, headers: Record<string, string> = {}) {
	const response = await fetch(`${baseUrl}/docs/mcp`, {
		method: 'POST',
		headers: { 'Content-Type': 'application/json', Accept: 'application/json, text/event-stream', ...headers },
		body: JSON.stringify(body),
	});
	const text = await response.text();
	return { status: response.status, headers: response.headers, json: text ? JSON.parse(text) : undefined };
}

async function callTool(name: string, args: unknown) {
	const { json } = await rpc({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } });
	return json;
}

test('initialize negotiates the protocol version and lists tools', async () => {
	const init = await rpc({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 't', version: '1' } } });
	assert.equal(init.status, 200);
	assert.equal(init.json.result.protocolVersion, '2025-06-18');
	assert.equal(init.json.result.serverInfo.name, 'submilli-docs');
	assert.equal(init.headers.get('mcp-session-id'), null);

	const unknownVersion = await rpc({ jsonrpc: '2.0', id: 2, method: 'initialize', params: { protocolVersion: '1999-01-01' } });
	assert.equal(unknownVersion.json.result.protocolVersion, '2025-11-25');

	const notification = await rpc({ jsonrpc: '2.0', method: 'notifications/initialized' });
	assert.equal(notification.status, 202);

	const list = await rpc({ jsonrpc: '2.0', id: 3, method: 'tools/list' }, { 'MCP-Protocol-Version': '2025-06-18' });
	assert.deepEqual(list.json.result.tools.map((tool: { name: string }) => tool.name), TOOLS.map((tool) => tool.name));
	for (const tool of list.json.result.tools) assert.equal(tool.annotations.readOnlyHint, true);
});

test('search_submilli_docs returns page URLs with anchors', async () => {
	events.length = 0;
	const result = (await callTool('search_submilli_docs', { query: 'not_a_user invited email', limit: 2 })).result;
	assert.equal(result.isError, undefined);
	assert.match(result.content[0].text, /^1\. Agent setup and troubleshooting › Sign-in returns not_a_user \(agents\)\n {3}https:\/\/docs\.example\/docs\/agents\/quickstart\/#sign-in-returns-not_a_user\n/);
	assert.deepEqual(events, [{ tool: 'search_submilli_docs', product: undefined, results: 1, isError: false }]);

	const none = (await callTool('search_submilli_docs', { query: 'zzzz' })).result;
	assert.equal(none.isError, undefined);
	assert.match(none.content[0].text, /No documentation matched/);
});

test('read_submilli_doc returns a page or one section with its subsections', async () => {
	const page = (await callTool('read_submilli_doc', { page: 'runtime/durable' })).result;
	assert.match(page.content[0].text, /^# Durable execution \[beta\]/);

	const section = (await callTool('read_submilli_doc', { page: 'https://submilli.ai/docs/agents/quickstart/#troubleshoot-setup' })).result;
	const text = section.content[0].text;
	assert.match(text, /Source: https:\/\/docs\.example\/docs\/agents\/quickstart\/#troubleshoot-setup/);
	assert.match(text, /## Troubleshoot setup/);
	assert.match(text, /### Sign-in returns not_a_user/);
	assert.doesNotMatch(text, /Pause scheduled learning/);

	const bySection = (await callTool('read_submilli_doc', { page: 'agents/quickstart', section: '#Pause-Scheduled-Learning' })).result;
	assert.match(bySection.content[0].text, /## Pause scheduled learning/);

	const missing = (await callTool('read_submilli_doc', { page: 'agents/quickstart', section: 'nope' })).result;
	assert.equal(missing.isError, true);
	assert.match(missing.content[0].text, /troubleshoot-setup/);

	const unknownPage = (await callTool('read_submilli_doc', { page: 'https://evil.example/docs/agents/quickstart' })).result;
	assert.equal(unknownPage.isError, true);
});

test('list_submilli_docs filters by product', async () => {
	const result = (await callTool('list_submilli_docs', { product: 'runtime' })).result;
	assert.equal(result.content[0].text, '- [Durable execution [beta]](https://docs.example/docs/runtime/durable/) (runtime): Resume runs after a restart.');
});

test('invalid tool arguments are tool errors the model can read', async () => {
	for (const [name, args] of [
		['search_submilli_docs', { query: 'x', limit: 50 }],
		['search_submilli_docs', { query: 'x', limit: 2.5 }],
		['search_submilli_docs', { query: 'x', limit: '5' }],
		['search_submilli_docs', { query: 'x', extra: true }],
		['search_submilli_docs', { query: 'x', product: 'other' }],
		['search_submilli_docs', {}],
		['read_submilli_doc', { page: 'agents/quickstart', section: '' }],
		['list_submilli_docs', []],
		['list_submilli_docs', { constructor: 1 }],
	] as const) {
		const result = (await callTool(name, args)).result;
		assert.equal(result?.isError, true, `${name} ${JSON.stringify(args)}`);
	}
});

test('protocol errors return JSON-RPC errors', async () => {
	assert.equal((await callTool('nope', {})).error.code, -32602);
	assert.equal((await rpc({ jsonrpc: '2.0', id: 9, method: 'resources/list' })).json.error.code, -32601);
	assert.equal((await rpc({ hello: 'world' })).json.error.code, -32600);
	assert.equal((await rpc(5)).json.error.code, -32600);
	for (const id of [{ a: 1 }, true, null]) {
		assert.deepEqual((await rpc({ jsonrpc: '2.0', id, method: 'ping' })).json.error.code, -32600, JSON.stringify(id));
	}
	assert.equal((await rpc({ jsonrpc: '2.0', method: 'notifications/initialized', params: [] })).status, 202);
	// The JSON-RPC 2.0 specification's own invalid Request example.
	assert.deepEqual((await rpc({ jsonrpc: '2.0', method: 1, params: 'bar' })).json, { jsonrpc: '2.0', id: null, error: { code: -32600, message: 'Invalid Request' } });
	assert.deepEqual((await rpc({ jsonrpc: '2.0', id: 7, method: 'ping', params: [] })).json, { jsonrpc: '2.0', id: 7, error: { code: -32602, message: 'params must be an object' } });
	assert.equal((await rpc({ jsonrpc: '2.0', id: 1, method: 'ping' }, { 'MCP-Protocol-Version': '1999-01-01' })).status, 400);
	assert.equal((await rpc([])).status, 400);

	const parse = await fetch(`${baseUrl}/docs/mcp`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{' });
	assert.equal(parse.status, 400);
	const tooLarge = await fetch(`${baseUrl}/docs/mcp`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: 'x'.repeat(1024 * 1024 + 1) });
	assert.equal(tooLarge.status, 413);
	for (const contentType of ['text/plain', 'application/json-patch+json']) {
		const response = await fetch(`${baseUrl}/docs/mcp`, { method: 'POST', headers: { 'Content-Type': contentType }, body: '{}' });
		assert.equal(response.status, 415, contentType);
	}
	const charset = await fetch(`${baseUrl}/docs/mcp`, { method: 'POST', headers: { 'Content-Type': 'Application/JSON; charset=utf-8' }, body: '{"jsonrpc":"2.0","id":1,"method":"ping"}' });
	assert.equal(charset.status, 200);
});

test('batches answer each request and skip notifications', async () => {
	const { json } = await rpc([
		{ jsonrpc: '2.0', id: 'a', method: 'ping' },
		{ jsonrpc: '2.0', method: 'notifications/initialized' },
		{ jsonrpc: '2.0', id: 'b', method: 'tools/list' },
	]);
	assert.deepEqual(json.map((reply: { id: string }) => reply.id), ['a', 'b']);
	assert.equal((await rpc([{ jsonrpc: '2.0', method: 'notifications/initialized' }])).status, 202);
});

test('HTTP routing: GET is refused, CORS preflight and health succeed', async () => {
	const get = await fetch(`${baseUrl}/docs/mcp`);
	assert.equal(get.status, 405);
	assert.equal(get.headers.get('allow'), 'POST, OPTIONS');
	const preflight = await fetch(`${baseUrl}/docs/mcp/`, { method: 'OPTIONS' });
	assert.equal(preflight.status, 204);
	assert.equal(preflight.headers.get('access-control-allow-origin'), '*');
	assert.equal((await fetch(`${baseUrl}/healthz`)).status, 200);
	assert.equal((await fetch(`${baseUrl}/mcp`)).status, 404);
});

test('tool calls report an unavailable corpus as a tool error', async () => {
	const down = createDocsServer({ origin: ORIGIN, mcpPath: '/mcp', refreshMs: 60_000, fetcher: fetcherFor({}) });
	await new Promise<void>((resolve) => down.server.listen(0, '127.0.0.1', resolve));
	try {
		const port = (down.server.address() as AddressInfo).port;
		const response = await fetch(`http://127.0.0.1:${port}/mcp`, {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'list_submilli_docs', arguments: {} } }),
		});
		const { result } = await response.json();
		assert.equal(result.isError, true);
		assert.match(result.content[0].text, /temporarily unavailable/);
	} finally {
		await new Promise<void>((resolve) => down.server.close(() => resolve()));
	}
});
