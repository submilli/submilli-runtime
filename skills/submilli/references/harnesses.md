# Connect the user's harness

Submilli is the execution boundary, not the model loop. Keep the user's harness
and provider. Do not introduce Submilli's own agent-server as a harness.

For embedded TypeScript Pi with an Agents External Channel, follow the
[Pi guide](pi.md) and stop here. The Blueprint, server credentials and session
cleanup below apply to Runtime integrations.

Choose just the relevant guide:

- [Deep Agents](deepagents.md): in Python, the `langchain-submilli` middleware
- [Vercel AI SDK](vercel.md): the `@submilli/ai-sdk` package
- [LangChain / LangGraph](langchain.md): `create_agent` takes the same middleware
- [Mastra](mastra.md): the `@submilli/mastra` package
- [OpenAI Agents SDK](https://submilli.ai/docs/tutorials/connect-openai-agents): in Python, the
  `openai-agents-submilli` toolkit
- [Claude Agent SDK](https://submilli.ai/docs/tutorials/connect-claude-agent-sdk)
- [Custom model loop / REST](custom-loop.md)

For the OpenAI and Claude SDKs, fetch the linked chapter through
https://submilli.ai/docs/llms.txt and inspect the project's installed SDK types
before implementing. Preserve the shared authentication, binding, and cleanup
rules below. If the chapter is unavailable, report that gap and use the
installed package's or SDK's documented interface without inventing signatures.

The book's [harness tutorial](https://submilli.ai/docs/tutorials/connect-a-harness)
uses a `research` blueprint, `userId`, external search credentials, and a
per-user notes volume. This reference uses an offline billing fixture with
`support-read` and `customerId`. Adapt the endpoint, binding, operations, and
dependencies together. A local first trial needs neither search credentials
nor a live model.

## Prepare a working Submilli endpoint

For an existing app, reuse its package, blueprint and authenticated identity.
For a fresh project, use this offline billing fixture before connecting a real
service. Install the CLI/server using [setup](setup.md), then:

1. In a new project directory, run
   `submilli build init @pied-piper/billing packages/billing`.
2. Replace `packages/billing/src/lib.ts` with the **smallest slice**
   `readBalance` example in [packages](packages.md). Replace the scaffold's
   `hello` test in `packages/billing/tests/lib.test.ts` with:

   ```typescript
   import { readBalance } from "@pied-piper/billing";
   function main(): void { assert(readBalance("pied_piper") === 6150); }
   ```

3. Save the **smallest slice** YAML in [blueprints](blueprints.md) as
   `blueprint.yaml`. It registers `support-read`, requires `customerId`, and
   permits only the bound customer's balance.
4. Run `submilli build check --deny-warnings`, `submilli build test --deny-warnings`,
   `submilli build publish-local --deny-warnings`, and `submilli blueprint lint --deny-warnings blueprint.yaml`.
5. Export `SUBMILLI_SERVER_TOKEN` (`openssl rand -hex 32`) and start
   `submilli-server --bind 127.0.0.1 --port 8128` in another terminal with
   the same variable ([setup](setup.md)).
6. Run `submilli server blueprint apply blueprint.yaml --server http://127.0.0.1:8128`.
   The MCP URL is now `http://127.0.0.1:8128/mcp/support-read`.

Before involving a model, verify the endpoint:

```sh
curl --fail-with-body http://127.0.0.1:8128/v1/execute \
  -H "Authorization: Bearer $SUBMILLI_SERVER_TOKEN" \
  -H 'content-type: application/json' \
  -d '{"blueprint":"support-read","variables":{"customerId":"pied_piper"},"code":"import { readBalance } from \"@pied-piper/billing\"; function main(): number { return readBalance(\"pied_piper\"); }"}'
```

Expect `result: "6150"`. Change only the program's argument to `hooli`:
expect a capability denial. Remove `variables`: expect `invalid_request` for
the missing binding. The fixture returns a constant; these checks prove the
policy path, not connectivity to a billing service. Replace it with reviewed
service operations only after this slice works. Each harness guide below
uses this fixture and labels its hard-coded demo identity explicitly.

## Adapt the harness

Inspect the project's installed dependency versions, lockfile, existing model
construction, and authenticated request handler. Check that version's official
API docs/types before generating code; do not upgrade the whole application
to match an example. Install only the missing integration dependencies using
the project's package manager. Include imports, configuration, a runnable
entrypoint, error handling, and a bounded loop when implementing an agent.

A harness with a dedicated package connects through it instead of MCP:
`langchain-submilli` for Python LangChain v1 and Deep Agents, `openai-agents-submilli`
for the OpenAI Agents SDK, `@submilli/ai-sdk` for the Vercel AI SDK, and
`@submilli/mastra` for Mastra. Each builds the same tools on the HTTP API, binds
variables from trusted application state, and keeps one session per conversation
or thread, so the endpoint, header and session rules below are handled for it.
The identity, audit and test rules still apply. See the harness's guide above.

The MCP endpoint is `http://127.0.0.1:8128/mcp/<blueprint-name>` using Streamable
HTTP. Load tools from that endpoint; preserve their names, schemas, and full
descriptions. The execution tool's description teaches the TypeScript subset;
discovery tools supply package and built-in declarations. Do not replace this
with a generic “execute JavaScript” schema or assume there is only one tool.

Send `Authorization: Bearer <token>` on every MCP and REST request, with the
token read from `SUBMILLI_SERVER_TOKEN` in the host process; a missing or
unknown token is `401`. [Setup](setup.md) covers giving the harness a `user`
token.

Bind session variables before MCP initialization, from authenticated and
authorized application state. Header format:
`submilli-variables: customerId=pied_piper` (multiple bindings use `;`).
Validate values against the application's ID format; never interpolate a
value containing `;`, CR, or LF. Clients that support it can use initialize
`_meta.variables` with string values instead. Values from a chat message are
not a trusted identity source.

Create a session/client for each identity binding; do not mutate headers on a
shared client or reuse one tenant's tool closures for another tenant. Keep the
session alive through the agent run, then close it, including on errors. In a
streaming response, cleanup belongs after stream completion/cancellation, not
immediately after creating the stream.

Audit the harness's other tools and subagents. Raw HTTP, shell execution, or
direct provider tools with business credentials can bypass Submilli entirely.
Restrict those paths if the user expects all business actions to be governed;
explain the actual boundary. Keep model credentials in the host application
and service credentials in the intended runtime/package credential path.

First test initialization, tool discovery, an allowed call, a cross-identity
denial, and missing-variable rejection deterministically. Run a live model
task only when the user has authorized that check and its credential/cost use.
An existing key alone is not authorization. Inspect transcript and results; never claim
a live model test passed when only a mocked adapter ran. Network-accessible
production servers need trusted ingress; variable binding alone is not auth.
