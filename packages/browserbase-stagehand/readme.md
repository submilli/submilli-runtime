# @submilli/browserbase-stagehand

Hosted Stagehand `act`, `extract`, and `observe` on a cloud browser, plus
multi-tab lifecycle (`openTab` and `closeTab`) over single-shot CDP WebSocket
RPC (`submilli:ws`). Browser actions go through the Stagehand session API and
can target a specific tab via `frameId`. Connection URLs and signing keys are
never returned. The API key identifies the project; this package never sends or
asks for a project id.

`act` and `extract` use a model to interpret natural-language instructions.
`session.act("click the Sign in button")` performs one action on the current
page. `session.extract("extract each product's name and price", schema)` reads
data without clicking or navigating. The optional schema is JSON Schema text
that specifies the result's shape; the extracted value is returned in `data`.
Instructions are ordinary text, not JavaScript or CSS selectors. `observe`
also takes natural language, but returns possible actions without running them.

## Install and bind the key

In an existing blueprint directory:

```sh
submilli install submilli/submilli-runtime @submilli/browserbase-stagehand
submilli blueprint add-package @submilli/browserbase-stagehand --no-capabilities
submilli blueprint secret add BROWSERBASE_API_KEY --store browserbase_api_key
submilli secret put browserbase_api_key
submilli blueprint capability add browserbase.com/stagehand.start
submilli blueprint capability add browserbase.com/stagehand
submilli blueprint capability add browserbase.com/navigate
```

Enter the key from [Browserbase settings](https://browserbase.com/settings) at the
hidden prompt. Programs never accept credentials as arguments. A harness can bind
the same name:

```yaml
secrets:
  BROWSERBASE_API_KEY:
    harness:
      required: true
```

`add-package` grants the package its derived HTTP, WebSocket, and secret permissions. Caller
operation grants remain separate. Leave any model provider key unset. Stagehand
inference uses Model Gateway on the Browserbase key. A placeholder provider key
is not accepted by this package. The free plan includes a limited allowance of
browser time, plus $5 of Model Gateway tokens. Proxies, Verified, and CAPTCHA
solving are separate grants and are not on the free plan.

## Saved login context

Choose the saved Browserbase Context in the blueprint/session configuration,
not in generated code. The package reads `BROWSERBASE_CONTEXT_ID` through
`submilli:variables`; `open` and `current` do not accept a `contextId` option.
Create the Context separately in Browserbase, declare this optional variable,
and bind its value when opening the runtime session:

```yaml
variables:
  BROWSERBASE_CONTEXT_ID: {}
```

The package needs `variables.get` filtered to
`name == "BROWSERBASE_CONTEXT_ID"`; `add-package` supplies that derived grant.
If the variable is absent, a new browser starts without a saved context and
`persistContext` is ignored. An
empty or malformed value is rejected, and a denied variable read is not treated
as absent. To save login changes when the browser closes, call
`StagehandSession.open({ persistContext: true })` with the variable bound.
Persistence defaults to false, so loading a context does not overwrite it.

## Authority

| Operation | Caller capability and truthful fields |
| --- | --- |
| `StagehandSession.open` and `StagehandSession.current` | `browserbase.com/stagehand.start { model, proxies, verified, solveCaptchas, keepAlive, region, timeoutSeconds, contextId, persistContext }` |
| `act`, `replay`, `observe`, `extract`, `closeTab`, `end` | `browserbase.com/stagehand {}` |
| `session.liveView` | `browserbase.com/liveView {}` |
| `session.goto`, `session.openTab` | `browserbase.com/navigate { host, path, protocol }` |

The browser id is not a grant field. It is created at runtime and changes every
browser. `current` checks `stagehand.start` even when it reuses a stored browser,
using the options that would apply if a new one had to be started. A host and
path grant covers the submitted URL, not redirects or subresources. The query
is not in the check.
Proxies, Verified, and `solveCaptchas` default to false and are sent explicitly,
because the Browserbase session API would otherwise enable CAPTCHA solving.
Custom proxy URLs and passwords are not accepted. Session timeout defaults to
300 seconds so a grant can cap it; the project default is not used.

`StagehandSession.open` and `StagehandSession.current` register cleanup.
`current` stores the id and region in the runtime session under `stagehand` and
reuses that browser while it is still pending or running. The first call also
needs `stagehand.start`. A non-default region uses its own Stagehand host
(`api.use1`, `api.euc1`, or `api.apse1`); `end` and session close use that same
host. `session.liveView` needs `browserbase.com/liveView` and returns the watch
link. The CDP URL is dropped because it embeds a signing key.

## Session lifecycle across `run` calls

`StagehandSession.current()` persists and reuses the same live browser across
multiple `run` tool calls in one agent session, so open tabs, login state, and
in-progress verification modals survive between calls.

Do **not** call `session.end()` in a `finally` block at the end of intermediate
exploratory `run` calls (for example mid-login, mid-2FA, or mid-checkout):
ending the browser destroys active tabs and modals and forces a cold browser
restart on the next `run` call.

1. **Multi-step exploratory turns:** Leave the browser open between intermediate
   `run` calls, reconnect via `StagehandSession.current()`, and call
   `session.end()` once in the final `run` call when the whole task finishes or
   stops permanently.
2. **Single-program runs and compiled Functions:** When the entire end-to-end
   flow executes inside one `run` call, wrap that whole program in one outer
   `try { ... } finally { session.end(); }`.

## Retries

Read-only and idempotent HTTP calls (`extract`, `observe`, `goto`, `end`
including session finalizers, `liveView`, and session liveness checks inside
`current`) retry transient HTTP `502`, `503`, and `504` responses up to 2 times
(3 total attempts) when the server does not send a positive `Retry-After`
header. Because the runtime has no sleep primitive, a `502`/`503`/`504`
carrying a positive `Retry-After` header (or HTTP-date) and HTTP `429` rate
limits stop immediately and throw `BrowserbaseError` with `retryAfter`
preserved.

Mutating calls (`act`, `replay`, `open`, `openTab`, and `closeTab`) are
strictly single-shot with zero automatic retries, so a gateway error after a
state-changing click or session start cannot double-submit a write or leak
duplicate browser sessions.

## Development

From the repository root:

```bash
submilli build test -p @submilli/browserbase-stagehand --skip-network
node --test packages/browserbase-stagehand/scripts/contract.test.mjs
```
