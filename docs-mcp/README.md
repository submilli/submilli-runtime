# Submilli Docs MCP

A public, read-only [MCP](https://modelcontextprotocol.io) server that lets coding agents search and read the Submilli documentation. It speaks Streamable HTTP and needs no sign-in.

It reads the Markdown export the docs site already publishes for agents (`/docs/llms.txt` and one `.md` file per page). Pages are refreshed every 15 minutes in the background, so a docs deploy reaches the server without a redeploy. If a refresh fails, the server keeps serving the last good copy and tries again after the next interval. A page that fails to load is skipped and logged; the rest are still served.

## Tools

| Tool | What it does |
| --- | --- |
| `search_submilli_docs` | Ranks documentation sections for a query. Returns titles, page URLs with section anchors and snippets. Optional `product` (`agents` or `runtime`) and `limit` (1–20). |
| `read_submilli_doc` | Returns one page as Markdown, or one section with its subsections. Accepts a docs URL, a path such as `/docs/agents/quickstart/`, or a slug such as `agents/quickstart`, with an optional `#anchor` or `section`. |
| `list_submilli_docs` | Lists every page with its title, URL and description. |

All tools are marked read-only. The server only reads pages listed in the docs index; it never fetches a URL a client supplies.

## Connect

Once hosted, add it to a coding agent:

```sh
claude mcp add --transport http submilli-docs https://mcp.submilli.ai/docs
```

```sh
codex mcp add submilli-docs --url https://mcp.submilli.ai/docs
```

## Run locally

Requires Node.js 22.18 or newer. There are no dependencies to install.

```sh
cd docs-mcp
npm start
```

The server listens on `http://0.0.0.0:8080/mcp`. The container image serves `/docs` instead. Check it with:

```sh
curl -s http://127.0.0.1:8080/mcp \
  -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_submilli_docs","arguments":{"query":"sign in"}}}'
```

To serve a local docs build, run `npx astro build` in `docs-site`, serve `docs-site/dist` (for example `python3 -m http.server 8765 --directory docs-site/dist`) and start the server with `SUBMILLI_DOCS_ORIGIN=http://127.0.0.1:8765`.

Run the tests with `npm test`. They use fixture pages and never reach the network.

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `PORT` | `8080` | Listening port. |
| `HOST` | `0.0.0.0` | Listening address. |
| `MCP_PATH` | `/mcp` (`/docs` in the container image) | Path that accepts MCP requests. Use `/docs` behind `mcp.submilli.ai`, or `/docs/mcp` behind `submilli.ai`. |
| `SUBMILLI_DOCS_ORIGIN` | `https://submilli.ai` | Site that publishes `/docs/llms.txt`. Result URLs use this origin. |
| `DOCS_REFRESH_SECONDS` | `900` | How long a loaded copy is served before a background refresh. |
| `POSTHOG_API_KEY` | unset | When set, sends one anonymous `docs_mcp_tool_called` event per tool call with the tool name, product filter, result count and error flag. Query text is never sent. |
| `POSTHOG_HOST` | `https://us.i.posthog.com` | PostHog ingestion host. |

`GET /healthz` returns `{"status":"ok"}` for load balancer checks.

## Deploy

The server is stateless: it issues no `Mcp-Session-Id` and opens no event stream, so `GET` on the MCP path returns `405`. Run any number of replicas behind a load balancer.

```sh
docker build -t submilli-docs-mcp docs-mcp
docker run -p 8080:8080 submilli-docs-mcp
```

The **Docs MCP** workflow tests every change and, on `main`, publishes `ghcr.io/submilli/submilli-docs-mcp:<commit>` and `:latest`. Publishing deploys nothing; roll out a tag on the chosen host.

After the first deploy, list the server in the [MCP registry](https://registry.modelcontextprotocol.io) from this folder with `mcp-publisher login github` and `mcp-publisher publish`. `server.json` points at `https://mcp.submilli.ai/docs`; change `remotes[0].url` first if it is hosted elsewhere.
