import assert from 'node:assert/strict';
import type { AddressInfo } from 'node:net';
import { after, before, test } from 'node:test';
import { DocsIndex, htmlPathFor, loadCorpus, parseIndex, slugify, splitSections, type Fetcher } from '../src/docs.ts';
import { createDocsServer, TOOLS, type ToolCallEvent } from '../src/server.ts';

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
		'- [Durable execution \\[beta\\]](https://docs.example/docs/runtime/durable.md): Resume runs after a restart.',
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
	'/docs/runtime/durable.md': '# Durable execution [beta]\n\nSource: https://docs.example/docs/runtime/durable.md\n\nFinished steps are not repeated after a server restart.\n',
};

const fakeFetch: Fetcher = async (url) => {
	const { origin, pathname } = new URL(url);
	if (origin !== ORIGIN) throw new Error(`unexpected fetch of ${url}`);
	const body = FILES[pathname];
	return body === undefined ? new Response('missing', { status: 404 }) : new Response(body);
};

test('parseIndex keeps same-origin docs links and assigns products', () => {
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

test('search ranks matching sections and filters by product', async () => {
	const index = new DocsIndex(await loadCorpus(ORIGIN, fakeFetch));
	const [first] = index.search('sign in Microsoft');
	assert.equal(first.section.anchor, 'sign-in-to-your-workspace');
	assert.equal(index.search('restart', { product: 'agents' }).length, 0);
	assert.equal(index.search('restart', { product: 'runtime' })[0].chapter.markdownPath, '/docs/runtime/durable.md');
	assert.deepEqual(index.search('  '), []);
});

test('find accepts URLs, paths and slugs, with anchors', async () => {
	const index = new DocsIndex(await loadCorpus(ORIGIN, fakeFetch));
	for (const reference of [
		'https://docs.example/docs/agents/quickstart/',
		'https://submilli.ai/docs/agents/quickstart.md',
		'/docs/agents/quickstart',
		'agents/quickstart',
	]) {
		assert.equal(index.find(reference)?.chapter.markdownPath, '/docs/agents/quickstart.md', reference);
	}
	assert.equal(index.find('/docs/')?.chapter.markdownPath, '/docs/index.md');
	assert.equal(index.find('agents/quickstart#troubleshoot-setup')?.anchor, 'troubleshoot-setup');
	assert.equal(index.find('agents/missing'), undefined);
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

async function callTool(name: string, args: Record<string, unknown>) {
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
	assert.equal(result.structuredContent.results[0].url, 'https://docs.example/docs/agents/quickstart/#sign-in-returns-not_a_user');
	assert.match(result.content[0].text, /Sign-in returns not_a_user/);
	assert.deepEqual(events, [{ tool: 'search_submilli_docs', product: undefined, results: 1, isError: false }]);
});

test('read_submilli_doc returns a page or one section with its subsections', async () => {
	const page = (await callTool('read_submilli_doc', { page: 'runtime/durable' })).result;
	assert.match(page.content[0].text, /^# Durable execution \[beta\]/);

	const section = (await callTool('read_submilli_doc', { page: 'https://submilli.ai/docs/agents/quickstart/#troubleshoot-setup' })).result;
	const text = section.content[0].text;
	assert.match(text, /## Troubleshoot setup/);
	assert.match(text, /### Sign-in returns not_a_user/);
	assert.doesNotMatch(text, /Pause scheduled learning/);

	const missing = (await callTool('read_submilli_doc', { page: 'agents/quickstart', section: 'nope' })).result;
	assert.equal(missing.isError, true);
	assert.match(missing.content[0].text, /troubleshoot-setup/);

	const unknownPage = (await callTool('read_submilli_doc', { page: 'https://evil.example/docs/steal' })).result;
	assert.equal(unknownPage.isError, true);
});

test('list_submilli_docs filters by product', async () => {
	const result = (await callTool('list_submilli_docs', { product: 'runtime' })).result;
	assert.deepEqual(result.structuredContent.pages.map((item: { url: string }) => item.url), ['https://docs.example/docs/runtime/durable/']);
});

test('invalid requests return JSON-RPC errors', async () => {
	assert.equal((await callTool('search_submilli_docs', { query: 'x', limit: 50 })).error.code, -32602);
	assert.equal((await callTool('search_submilli_docs', { query: 'x', extra: true })).error.code, -32602);
	assert.equal((await callTool('nope', {})).error.code, -32602);
	assert.equal((await rpc({ jsonrpc: '2.0', id: 9, method: 'resources/list' })).json.error.code, -32601);
	assert.equal((await rpc({ hello: 'world' })).json.error.code, -32600);
	assert.equal((await rpc({ jsonrpc: '2.0', id: 1, method: 'ping' }, { 'MCP-Protocol-Version': '1999-01-01' })).status, 400);

	const parse = await fetch(`${baseUrl}/docs/mcp`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{' });
	assert.equal(parse.status, 400);
	const tooLarge = await fetch(`${baseUrl}/docs/mcp`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: 'x'.repeat(1024 * 1024 + 1) });
	assert.equal(tooLarge.status, 413);
	const wrongType = await fetch(`${baseUrl}/docs/mcp`, { method: 'POST', headers: { 'Content-Type': 'text/plain' }, body: '{}' });
	assert.equal(wrongType.status, 415);
});

test('batches answer each request and skip notifications', async () => {
	const { json } = await rpc([
		{ jsonrpc: '2.0', id: 'a', method: 'ping' },
		{ jsonrpc: '2.0', method: 'notifications/initialized' },
		{ jsonrpc: '2.0', id: 'b', method: 'tools/list' },
	]);
	assert.deepEqual(json.map((reply: { id: string }) => reply.id), ['a', 'b']);
});

test('HTTP routing: GET is refused, CORS preflight and health succeed', async () => {
	const get = await fetch(`${baseUrl}/docs/mcp`);
	assert.equal(get.status, 405);
	assert.equal(get.headers.get('allow'), 'POST, OPTIONS');
	const preflight = await fetch(`${baseUrl}/docs/mcp`, { method: 'OPTIONS' });
	assert.equal(preflight.status, 204);
	assert.equal(preflight.headers.get('access-control-allow-origin'), '*');
	assert.equal((await fetch(`${baseUrl}/healthz`)).status, 200);
	assert.equal((await fetch(`${baseUrl}/mcp`)).status, 404);
});
