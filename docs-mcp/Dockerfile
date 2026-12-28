# Submilli Docs MCP: a stateless Streamable HTTP MCP server for the public docs.
FROM node:22-alpine
WORKDIR /app
# /docs matches the registry URL, https://mcp.submilli.ai/docs.
ENV NODE_ENV=production PORT=8080 MCP_PATH=/docs
COPY package.json ./
COPY src ./src
USER node
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s CMD wget -qO- "http://127.0.0.1:${PORT}/healthz" >/dev/null || exit 1
CMD ["node", "--experimental-strip-types", "src/main.ts"]
