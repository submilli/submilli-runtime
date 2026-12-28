// A stateless Streamable HTTP MCP server for the public Submilli documentation.
// Every request is answered with one JSON response; the server keeps no
// sessions and opens no event streams, so any number of replicas can sit
// behind a load balancer. All tools are read-only over public documentation.

import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { DocsIndex, loadCorpus, sectionMarkdown, type Fetcher, type Product } from './docs.ts';

export const SERVER_NAME = 'submilli-docs';
export const SERVER_VERSION = '0.1.0';
export const SUPPORTED_PROTOCOL_VERSIONS = ['2025-11-25', '2025-06-18', '2025-03-26', '2024-11-05'];
const MAX_BODY_BYTES = 1024 * 1024;
const MAX_QUERY_LENGTH = 500;

const INSTRUCTIONS = [
	'Search and read the public documentation for Submilli Agents (the hosted product for business agents)',
	'and Submilli Runtime (the open-source, self-hosted runtime for agent-written TypeScript).',
	'Call search_submilli_docs first, then read_submilli_doc with a returned URL to read the full section.',
	'Cite the HTML URL when you answer.',
].join(' ');

export interface DocsServerOptions {
	/** Site that publishes `/docs/llms.txt`. */
	origin: string;
	/** Path that accepts MCP requests, such as `/mcp` or `/docs/mcp`. */
	mcpPath: string;
	/** How long a loaded corpus is served before it is refreshed in the background. */
	refreshMs: number;
	fetcher: Fetcher;
	/** Called once per tool call, for usage analytics. Never receives query text. */
	onToolCall?: (event: ToolCallEvent) => void;
	log?: (message: string) => void;
}

export interface ToolCallEvent {
	tool: string;
	product?: Product;
	results: number;
	isError: boolean;
}

/**
 * Holds the current documentation index. A failed refresh keeps serving the
 * last good corpus; only the very first load can fail a request.
 */
export class Corpus {
	private index?: DocsIndex;
	private loadedAt = 0;
	private pending?: Promise<DocsIndex>;
	private readonly options: Pick<DocsServerOptions, 'origin' | 'fetcher' | 'refreshMs' | 'log'>;

	constructor(options: Pick<DocsServerOptions, 'origin' | 'fetcher' | 'refreshMs' | 'log'>) {
		this.options = options;
	}

	async get(): Promise<DocsIndex> {
		if (!this.index) return this.refresh();
		if (Date.now() - this.loadedAt > this.options.refreshMs) {
			this.refresh().catch((error) => this.options.log?.(`Documentation refresh failed: ${String(error)}`));
		}
		return this.index;
	}

	refresh(): Promise<DocsIndex> {
		this.pending ??= loadCorpus(this.options.origin, this.options.fetcher)
			.then((chapters) => {
				this.index = new DocsIndex(chapters);
				this.loadedAt = Date.now();
				this.options.log?.(`Loaded ${chapters.length} documentation chapters from ${this.options.origin}`);
				return this.index;
			})
			.finally(() => {
				this.pending = undefined;
			});
		return this.pending;
	}
}

const PRODUCT_SCHEMA = {
	type: 'string',
	enum: ['agents', 'runtime'],
	description: 'Limit results to Submilli Agents (hosted) or Submilli Runtime (open source). Omit to search both.',
};

const READ_ONLY = { readOnlyHint: true, destructiveHint: false, idempotentHint: true, openWorldHint: false };

export const TOOLS = [
	{
		name: 'search_submilli_docs',
		title: 'Search Submilli docs',
		description:
			'Search the Submilli Agents and Submilli Runtime documentation. Returns the best-matching sections with a title, URL and snippet.',
		inputSchema: {
			type: 'object',
			properties: {
				query: { type: 'string', minLength: 1, maxLength: MAX_QUERY_LENGTH, description: 'Words to search for, such as "Slack approval" or "durable execution".' },
				product: PRODUCT_SCHEMA,
				limit: { type: 'integer', minimum: 1, maximum: 20, default: 5, description: 'Maximum number of sections to return.' },
			},
			required: ['query'],
			additionalProperties: false,
		},
		annotations: { title: 'Search Submilli docs', ...READ_ONLY },
	},
	{
		name: 'read_submilli_doc',
		title: 'Read a Submilli docs page',
		description:
			'Read one documentation page as Markdown, or one section of it. Pass a URL from search results or list_submilli_docs, a path such as /docs/agents/quickstart/, or a slug such as agents/quickstart. Add #anchor or the section argument to read one section.',
		inputSchema: {
			type: 'object',
			properties: {
				page: { type: 'string', minLength: 1, maxLength: 2048, description: 'Docs URL, path or slug, optionally with a #section anchor.' },
				section: { type: 'string', maxLength: 200, description: 'Section anchor, such as "troubleshoot-setup". Overrides an anchor in page.' },
			},
			required: ['page'],
			additionalProperties: false,
		},
		annotations: { title: 'Read a Submilli docs page', ...READ_ONLY },
	},
	{
		name: 'list_submilli_docs',
		title: 'List Submilli docs pages',
		description: 'List every documentation page with its title, URL and one-line description.',
		inputSchema: {
			type: 'object',
			properties: { product: PRODUCT_SCHEMA },
			additionalProperties: false,
		},
		annotations: { title: 'List Submilli docs pages', ...READ_ONLY },
	},
];

interface JsonRpcRequest {
	jsonrpc: '2.0';
	id?: string | number | null;
	method: string;
	params?: Record<string, unknown>;
}

interface ToolResult {
	content: { type: 'text'; text: string }[];
	structuredContent?: Record<string, unknown>;
	isError?: boolean;
}

class InvalidParams extends Error {}

export function createDocsServer(options: DocsServerOptions): { server: Server; corpus: Corpus } {
	const corpus = new Corpus(options);
	const server = createServer((request, response) => {
		handle(request, response, options, corpus).catch((error) => {
			options.log?.(`Unhandled request error: ${String(error)}`);
			if (!response.headersSent) sendJson(response, 500, { error: 'internal_error' });
			else response.end();
		});
	});
	return { server, corpus };
}

async function handle(request: IncomingMessage, response: ServerResponse, options: DocsServerOptions, corpus: Corpus) {
	setCors(response);
	const url = new URL(request.url ?? '/', 'http://localhost');
	const path = url.pathname.replace(/\/+$/, '') || '/';

	if (path === '/healthz') return sendJson(response, 200, { status: 'ok' });
	if (path !== options.mcpPath) return sendJson(response, 404, { error: 'not_found' });

	if (request.method === 'OPTIONS') {
		response.writeHead(204).end();
		return;
	}
	if (request.method !== 'POST') {
		// This server never sends server-initiated messages, so it offers no SSE stream.
		response.writeHead(405, { Allow: 'POST, OPTIONS', 'Content-Type': 'application/json' });
		response.end(JSON.stringify({ error: 'method_not_allowed' }));
		return;
	}

	const protocolHeader = request.headers['mcp-protocol-version'];
	if (typeof protocolHeader === 'string' && !SUPPORTED_PROTOCOL_VERSIONS.includes(protocolHeader)) {
		return sendJson(response, 400, rpcError(null, -32600, `Unsupported MCP-Protocol-Version: ${protocolHeader}`));
	}

	const contentType = request.headers['content-type'] ?? '';
	if (!/^application\/json\b/i.test(contentType)) {
		return sendJson(response, 415, rpcError(null, -32600, 'Content-Type must be application/json'));
	}

	let body: unknown;
	try {
		body = JSON.parse(await readBody(request));
	} catch (error) {
		if (error instanceof BodyTooLarge) return sendJson(response, 413, rpcError(null, -32600, 'Request body is too large'));
		return sendJson(response, 400, rpcError(null, -32700, 'Parse error'));
	}

	// Batches were removed in protocol 2025-06-18 but older clients may still send them.
	const messages = Array.isArray(body) ? body : [body];
	if (messages.length === 0) return sendJson(response, 400, rpcError(null, -32600, 'Empty batch'));
	const replies = [];
	for (const message of messages) {
		const reply = await dispatch(message, options, corpus);
		if (reply) replies.push(reply);
	}
	if (replies.length === 0) {
		response.writeHead(202).end();
		return;
	}
	sendJson(response, 200, Array.isArray(body) ? replies : replies[0]);
}

async function dispatch(message: unknown, options: DocsServerOptions, corpus: Corpus): Promise<object | undefined> {
	if (!isRequest(message)) {
		// Responses from the client need no reply; anything else is malformed.
		if (isObject(message) && message.jsonrpc === '2.0' && ('result' in message || 'error' in message)) return undefined;
		return rpcError(null, -32600, 'Invalid Request');
	}
	const isNotification = !('id' in message);
	const id = message.id ?? null;
	try {
		const result = await call(message, options, corpus);
		return isNotification ? undefined : { jsonrpc: '2.0', id, result };
	} catch (error) {
		if (isNotification) return undefined;
		if (error instanceof InvalidParams) return rpcError(id, -32602, error.message);
		if (error instanceof MethodNotFound) return rpcError(id, -32601, `Method not found: ${message.method}`);
		options.log?.(`${message.method} failed: ${String(error)}`);
		return rpcError(id, -32603, 'Internal error');
	}
}

class MethodNotFound extends Error {}

async function call(message: JsonRpcRequest, options: DocsServerOptions, corpus: Corpus): Promise<object> {
	const params = message.params ?? {};
	switch (message.method) {
		case 'initialize': {
			const requested = params.protocolVersion;
			const protocolVersion =
				typeof requested === 'string' && SUPPORTED_PROTOCOL_VERSIONS.includes(requested) ? requested : SUPPORTED_PROTOCOL_VERSIONS[0];
			return {
				protocolVersion,
				capabilities: { tools: { listChanged: false } },
				serverInfo: { name: SERVER_NAME, title: 'Submilli Docs', version: SERVER_VERSION, websiteUrl: 'https://submilli.ai/docs/' },
				instructions: INSTRUCTIONS,
			};
		}
		case 'ping':
			return {};
		case 'tools/list':
			return { tools: TOOLS };
		case 'tools/call':
			return callTool(params, options, corpus);
		default:
			if (message.method.startsWith('notifications/')) return {};
			throw new MethodNotFound();
	}
}

async function callTool(params: Record<string, unknown>, options: DocsServerOptions, corpus: Corpus): Promise<ToolResult> {
	const name = params.name;
	const args = params.arguments ?? {};
	if (typeof name !== 'string') throw new InvalidParams('Tool name is required');
	if (!isObject(args)) throw new InvalidParams('Tool arguments must be an object');
	const tool = TOOLS.find((candidate) => candidate.name === name);
	if (!tool) throw new InvalidParams(`Unknown tool: ${name}`);
	const allowed = Object.keys(tool.inputSchema.properties);
	const unknown = Object.keys(args).filter((key) => !allowed.includes(key));
	if (unknown.length) throw new InvalidParams(`Unknown argument: ${unknown.join(', ')}`);

	const product = optionalProduct(args.product);
	const index = await corpus.get();
	const origin = options.origin.replace(/\/+$/, '');
	let result: ToolResult;
	let results = 0;

	if (name === 'search_submilli_docs') {
		const query = requiredString(args.query, 'query', MAX_QUERY_LENGTH);
		const limit = optionalLimit(args.limit);
		const hits = index.search(query, { product, limit });
		results = hits.length;
		const items = hits.map((hit) => ({
			title: hit.chapter.title,
			section: hit.section.depth > 1 ? hit.section.heading : undefined,
			product: hit.chapter.product,
			url: `${origin}${hit.chapter.htmlPath}${hit.section.anchor ? `#${hit.section.anchor}` : ''}`,
			markdownUrl: `${origin}${hit.chapter.markdownPath}`,
			snippet: hit.snippet,
		}));
		const text = items.length
			? items.map((item, position) => `${position + 1}. ${item.title}${item.section ? ` › ${item.section}` : ''}\n   ${item.url}\n   ${item.snippet}`).join('\n\n')
			: `No documentation matched "${query}". Try fewer or different words, or call list_submilli_docs.`;
		result = { content: [{ type: 'text', text }], structuredContent: { results: items } };
	} else if (name === 'read_submilli_doc') {
		const page = requiredString(args.page, 'page', 2048);
		const found = index.find(page);
		if (!found) {
			result = errorResult(`No documentation page matches "${page}". Use a URL from search_submilli_docs or list_submilli_docs.`);
		} else {
			const anchor = args.section === undefined ? found.anchor : requiredString(args.section, 'section', 200).replace(/^#/, '');
			const { chapter } = found;
			const body = anchor ? sectionMarkdown(chapter, anchor) : chapter.markdown;
			if (body === undefined) {
				const anchors = chapter.sections.filter((section) => section.anchor).map((section) => section.anchor);
				result = errorResult(`"${chapter.title}" has no section "${anchor}". Sections: ${anchors.join(', ')}`);
			} else {
				results = 1;
				const url = `${origin}${chapter.htmlPath}${anchor ? `#${anchor}` : ''}`;
				result = { content: [{ type: 'text', text: anchor ? `# ${chapter.title}\n\nSource: ${url}\n\n${body}` : body }] };
			}
		}
	} else {
		const chapters = index.chapters.filter((chapter) => !product || chapter.product === product);
		results = chapters.length;
		const items = chapters.map((chapter) => ({
			title: chapter.title,
			product: chapter.product,
			url: `${origin}${chapter.htmlPath}`,
			description: chapter.description,
		}));
		const text = items.map((item) => `- [${item.title}](${item.url}) (${item.product}): ${item.description}`).join('\n');
		result = { content: [{ type: 'text', text }], structuredContent: { pages: items } };
	}

	options.onToolCall?.({ tool: name, product, results, isError: result.isError === true });
	return result;
}

function errorResult(text: string): ToolResult {
	return { content: [{ type: 'text', text }], isError: true };
}

function requiredString(value: unknown, field: string, maxLength: number): string {
	if (typeof value !== 'string' || !value.trim()) throw new InvalidParams(`${field} must be a non-empty string`);
	if (value.length > maxLength) throw new InvalidParams(`${field} must be at most ${maxLength} characters`);
	return value.trim();
}

function optionalProduct(value: unknown): Product | undefined {
	if (value === undefined) return undefined;
	if (value === 'agents' || value === 'runtime') return value;
	throw new InvalidParams('product must be "agents" or "runtime"');
}

function optionalLimit(value: unknown): number {
	if (value === undefined) return 5;
	if (typeof value !== 'number' || !Number.isInteger(value) || value < 1 || value > 20) {
		throw new InvalidParams('limit must be an integer from 1 to 20');
	}
	return value;
}

function isObject(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isRequest(value: unknown): value is JsonRpcRequest {
	return isObject(value) && value.jsonrpc === '2.0' && typeof value.method === 'string' && (value.params === undefined || isObject(value.params));
}

function rpcError(id: JsonRpcRequest['id'], code: number, message: string) {
	return { jsonrpc: '2.0', id, error: { code, message } };
}

function sendJson(response: ServerResponse, status: number, body: unknown) {
	response.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
	response.end(JSON.stringify(body));
}

// The documentation is public and the server accepts no credentials, so any
// browser origin may call it. There is nothing for a cross-origin page to steal.
function setCors(response: ServerResponse) {
	response.setHeader('Access-Control-Allow-Origin', '*');
	response.setHeader('Access-Control-Allow-Methods', 'POST, OPTIONS');
	response.setHeader('Access-Control-Allow-Headers', 'Content-Type, Accept, Mcp-Protocol-Version, Mcp-Session-Id, Last-Event-ID');
	response.setHeader('Access-Control-Max-Age', '86400');
}

class BodyTooLarge extends Error {}

async function readBody(request: IncomingMessage): Promise<string> {
	const chunks: Buffer[] = [];
	let size = 0;
	for await (const chunk of request) {
		size += chunk.length;
		if (size > MAX_BODY_BYTES) throw new BodyTooLarge();
		chunks.push(chunk);
	}
	return Buffer.concat(chunks).toString('utf8');
}
