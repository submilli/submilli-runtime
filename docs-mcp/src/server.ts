// A stateless Streamable HTTP MCP server for the public Submilli documentation.
// Every request is answered with one JSON response; the server keeps no
// sessions and opens no event streams, so any number of replicas can sit
// behind a load balancer. All tools are read-only over public documentation.

import { readFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { DocsIndex, loadCorpus, sectionMarkdown, type Fetcher, type Product } from './docs.ts';

export const SERVER_NAME = 'submilli-docs';
export const SERVER_VERSION: string = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')).version;
export const SUPPORTED_PROTOCOL_VERSIONS = ['2025-11-25', '2025-06-18', '2025-03-26', '2024-11-05'];
const WEBSITE_URL = 'https://submilli.ai/docs/';
const MAX_BODY_BYTES = 1024 * 1024;
const MAX_QUERY_LENGTH = 500;
const MAX_PAGE_LENGTH = 2048;
const MAX_SECTION_LENGTH = 200;
const DEFAULT_LIMIT = 5;
const MAX_LIMIT = 20;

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

type CorpusOptions = Pick<DocsServerOptions, 'origin' | 'fetcher' | 'refreshMs' | 'log'>;

interface JsonRpcRequest {
	jsonrpc: '2.0';
	id?: string | number | null;
	method: string;
	params?: Record<string, unknown>;
}

interface ToolResult {
	content: { type: 'text'; text: string }[];
	isError?: boolean;
}

/** A tool's outcome plus the number of pages or sections it returned, for analytics. */
interface ToolOutcome {
	result: ToolResult;
	results: number;
}

/** Arguments a tool rejects. Reported as a tool error so the model can correct itself. */
class InvalidArguments extends Error {}
/** A malformed `tools/call` request, reported as JSON-RPC invalid params. */
class InvalidParams extends Error {}
class MethodNotFound extends Error {}
class BodyTooLarge extends Error {}

/**
 * Holds the current documentation index. A failed refresh keeps serving the
 * last good corpus and is retried after another refresh interval. Until the
 * first load succeeds, each request retries it; concurrent requests share one
 * attempt.
 */
export class Corpus {
	private index?: DocsIndex;
	private nextRefreshAt = 0;
	private pending?: Promise<DocsIndex>;
	private readonly options: CorpusOptions;

	constructor(options: CorpusOptions) {
		this.options = options;
	}

	async get(): Promise<DocsIndex> {
		if (!this.index) return this.refresh();
		if (Date.now() >= this.nextRefreshAt) {
			this.refresh().catch((error) => this.options.log?.(`Documentation refresh failed: ${String(error)}`));
		}
		return this.index;
	}

	refresh(): Promise<DocsIndex> {
		if (this.pending) return this.pending;
		this.nextRefreshAt = Date.now() + this.options.refreshMs;
		const skipped = (path: string, error: unknown) => this.options.log?.(`Skipped ${path}: ${String(error)}`);
		this.pending = loadCorpus(this.options.origin, this.options.fetcher, skipped)
			.then((chapters) => {
				this.index = new DocsIndex(chapters, this.options.origin);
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
				limit: { type: 'integer', minimum: 1, maximum: MAX_LIMIT, default: DEFAULT_LIMIT, description: 'Maximum number of sections to return.' },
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
				page: { type: 'string', minLength: 1, maxLength: MAX_PAGE_LENGTH, description: 'Docs URL, path or slug, optionally with a #section anchor.' },
				section: { type: 'string', minLength: 1, maxLength: MAX_SECTION_LENGTH, description: 'Section anchor, such as "troubleshoot-setup". Overrides an anchor in page.' },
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
	if (!/^application\/json\s*(;|$)/i.test(contentType)) {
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
	if (!isObject(message) || message.jsonrpc !== '2.0') return rpcError(null, -32600, 'Invalid Request');
	// Responses from the client need no reply.
	if (!('method' in message) && ('result' in message || 'error' in message)) return undefined;
	// Without a valid method the message is neither a request nor a notification.
	if (typeof message.method !== 'string') return rpcError(isRequestId(message.id) ? message.id : null, -32600, 'Invalid Request');
	const isNotification = !('id' in message);
	if (!isNotification && !isRequestId(message.id)) return rpcError(null, -32600, 'id must be a string or number');
	const id = isNotification ? null : (message.id as string | number);
	if (message.params !== undefined && !isObject(message.params)) return isNotification ? undefined : rpcError(id, -32602, 'params must be an object');

	const request = message as unknown as JsonRpcRequest;
	try {
		const result = await call(request, options, corpus);
		return isNotification ? undefined : { jsonrpc: '2.0', id, result };
	} catch (error) {
		if (isNotification) return undefined;
		if (error instanceof InvalidParams) return rpcError(id, -32602, error.message);
		if (error instanceof MethodNotFound) return rpcError(id, -32601, `Method not found: ${request.method}`);
		options.log?.(`${request.method} failed: ${String(error)}`);
		return rpcError(id, -32603, 'Internal error');
	}
}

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
				serverInfo: { name: SERVER_NAME, title: 'Submilli Docs', version: SERVER_VERSION, websiteUrl: WEBSITE_URL },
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

/**
 * Validates the call, runs the named tool and reports it for analytics.
 * Argument problems and an unavailable corpus become tool errors, which the
 * model can read; an unknown tool is a protocol error.
 */
async function callTool(params: Record<string, unknown>, options: DocsServerOptions, corpus: Corpus): Promise<ToolResult> {
	const name = params.name;
	const args = params.arguments ?? {};
	if (typeof name !== 'string') throw new InvalidParams('Tool name is required');
	const tool = TOOLS.find((candidate) => candidate.name === name);
	if (!tool) throw new InvalidParams(`Unknown tool: ${name}`);

	const origin = options.origin.replace(/\/+$/, '');
	let product: Product | undefined;
	let outcome: ToolOutcome;
	try {
		if (!isObject(args)) throw new InvalidArguments('Tool arguments must be an object');
		const unknown = Object.keys(args).filter((key) => !Object.hasOwn(tool.inputSchema.properties, key));
		if (unknown.length) throw new InvalidArguments(`Unknown argument: ${unknown.join(', ')}`);
		product = optionalProduct(args.product);
		if (name === 'search_submilli_docs') outcome = await searchDocs(args, product, corpus, origin);
		else if (name === 'read_submilli_doc') outcome = await readDoc(args, corpus, origin);
		else outcome = await listDocs(product, corpus, origin);
	} catch (error) {
		if (error instanceof InvalidArguments) {
			outcome = { result: errorResult(error.message), results: 0 };
		} else {
			options.log?.(`${name} failed: ${String(error)}`);
			outcome = { result: errorResult('The documentation is temporarily unavailable. Try again shortly.'), results: 0 };
		}
	}

	options.onToolCall?.({ tool: name, product, results: outcome.results, isError: outcome.result.isError === true });
	return outcome.result;
}

async function searchDocs(args: Record<string, unknown>, product: Product | undefined, corpus: Corpus, origin: string): Promise<ToolOutcome> {
	const query = requiredString(args.query, 'query', MAX_QUERY_LENGTH);
	const limit = optionalLimit(args.limit);
	const hits = (await corpus.get()).search(query, { product, limit });
	if (hits.length === 0) {
		return { result: textResult(`No documentation matched "${query}". Try fewer or different words, or call list_submilli_docs.`), results: 0 };
	}
	const text = hits
		.map((hit, position) => {
			const section = hit.section.depth > 1 ? ` › ${hit.section.heading}` : '';
			const url = `${origin}${hit.chapter.htmlPath}${hit.section.anchor ? `#${hit.section.anchor}` : ''}`;
			return `${position + 1}. ${hit.chapter.title}${section} (${hit.chapter.product})\n   ${url}\n   ${hit.snippet}`;
		})
		.join('\n\n');
	return { result: textResult(text), results: hits.length };
}

async function readDoc(args: Record<string, unknown>, corpus: Corpus, origin: string): Promise<ToolOutcome> {
	const page = requiredString(args.page, 'page', MAX_PAGE_LENGTH);
	const section = args.section === undefined ? undefined : requiredString(args.section, 'section', MAX_SECTION_LENGTH);
	const found = (await corpus.get()).find(page);
	if (!found) {
		throw new InvalidArguments(`No documentation page matches "${page}". Use a URL from search_submilli_docs or list_submilli_docs.`);
	}
	const { chapter } = found;
	const anchor = section === undefined ? found.anchor : section.replace(/^#/, '').toLowerCase();
	if (!anchor) return { result: textResult(chapter.markdown), results: 1 };

	const body = sectionMarkdown(chapter, anchor);
	if (body === undefined) {
		const anchors = chapter.sections.filter((candidate) => candidate.anchor).map((candidate) => candidate.anchor);
		throw new InvalidArguments(`"${chapter.title}" has no section "${anchor}". Sections: ${anchors.join(', ')}`);
	}
	const url = `${origin}${chapter.htmlPath}#${anchor}`;
	return { result: textResult(`# ${chapter.title}\n\nSource: ${url}\n\n${body}`), results: 1 };
}

async function listDocs(product: Product | undefined, corpus: Corpus, origin: string): Promise<ToolOutcome> {
	const chapters = (await corpus.get()).chapters.filter((chapter) => !product || chapter.product === product);
	const text = chapters
		.map((chapter) => `- [${chapter.title}](${origin}${chapter.htmlPath}) (${chapter.product}): ${chapter.description}`)
		.join('\n');
	return { result: textResult(text), results: chapters.length };
}

function textResult(text: string): ToolResult {
	return { content: [{ type: 'text', text }] };
}

function errorResult(text: string): ToolResult {
	return { content: [{ type: 'text', text }], isError: true };
}

function requiredString(value: unknown, field: string, maxLength: number): string {
	if (typeof value !== 'string' || !value.trim()) throw new InvalidArguments(`${field} must be a non-empty string`);
	if (value.length > maxLength) throw new InvalidArguments(`${field} must be at most ${maxLength} characters`);
	return value.trim();
}

function optionalProduct(value: unknown): Product | undefined {
	if (value === undefined) return undefined;
	if (value === 'agents' || value === 'runtime') return value;
	throw new InvalidArguments('product must be "agents" or "runtime"');
}

function optionalLimit(value: unknown): number {
	if (value === undefined) return DEFAULT_LIMIT;
	if (typeof value !== 'number' || !Number.isInteger(value) || value < 1 || value > MAX_LIMIT) {
		throw new InvalidArguments(`limit must be an integer from 1 to ${MAX_LIMIT}`);
	}
	return value;
}

function isObject(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isRequestId(value: unknown): value is string | number {
	return typeof value === 'string' || typeof value === 'number';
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
