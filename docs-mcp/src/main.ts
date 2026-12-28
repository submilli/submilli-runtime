// Starts the Submilli Docs MCP server from environment variables. See README.md.

import { randomUUID } from 'node:crypto';
import { createDocsServer, SERVER_VERSION, type ToolCallEvent } from './server.ts';

const port = Number(process.env.PORT ?? 8080);
const host = process.env.HOST ?? '0.0.0.0';
const origin = process.env.SUBMILLI_DOCS_ORIGIN ?? 'https://submilli.ai';
const mcpPath = normalizePath(process.env.MCP_PATH ?? '/mcp');
const refreshMs = Number(process.env.DOCS_REFRESH_SECONDS ?? 900) * 1000;

if (!Number.isInteger(port) || port < 0 || port > 65535) throw new Error(`PORT must be a TCP port, not ${process.env.PORT}`);
if (!Number.isFinite(refreshMs) || refreshMs <= 0) throw new Error('DOCS_REFRESH_SECONDS must be a positive number');

const log = (message: string) => console.log(`${new Date().toISOString()} ${message}`);

const { server, corpus } = createDocsServer({
	origin,
	mcpPath,
	refreshMs,
	fetcher: fetch,
	onToolCall: posthogCapture(),
	log,
});

server.listen(port, host, () => {
	log(`Submilli Docs MCP ${SERVER_VERSION} listening on http://${host}:${port}${mcpPath}`);
	// Warm the corpus so the first client does not wait for it.
	corpus.refresh().catch((error) => log(`Initial documentation load failed: ${String(error)}`));
});

for (const signal of ['SIGINT', 'SIGTERM'] as const) {
	process.on(signal, () => server.close(() => process.exit(0)));
}

function normalizePath(path: string): string {
	const trimmed = `/${path.replace(/^\/+|\/+$/g, '')}`;
	return trimmed === '/' ? '/mcp' : trimmed;
}

/**
 * Sends one anonymous event per tool call to PostHog when POSTHOG_API_KEY is
 * set. Events carry the tool name, product filter and result count only: no
 * query text, client address or person profile.
 */
function posthogCapture(): ((event: ToolCallEvent) => void) | undefined {
	const apiKey = process.env.POSTHOG_API_KEY;
	if (!apiKey) return undefined;
	const endpoint = new URL('/i/v0/e/', process.env.POSTHOG_HOST ?? 'https://us.i.posthog.com').href;
	const instance = randomUUID();
	return (event) => {
		const body = {
			api_key: apiKey,
			event: 'docs_mcp_tool_called',
			distinct_id: `docs-mcp-${instance}`,
			properties: {
				tool: event.tool,
				product: event.product ?? 'all',
				results: event.results,
				is_error: event.isError,
				server_version: SERVER_VERSION,
				$process_person_profile: false,
			},
		};
		fetch(endpoint, {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify(body),
			signal: AbortSignal.timeout(5000),
		}).catch((error) => log(`Analytics event failed: ${String(error)}`));
	};
}
