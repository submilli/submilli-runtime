# Embedded TypeScript Pi with Submilli Agents

Follow [Embed Pi with External Channels](https://submilli.ai/docs/agents/embedded-pi/)
for the runnable order example, setup, expected output and cleanup. Verified
2026-12-29 with Agents development build `f48695ab`, Node 24.14.1, Pi 1.10.0 and the
[TypeScript workspace](https://github.com/submilli/submilli-typescript/tree/main/packages/pi)
(`@submilli/pi` 0.1.0 and `@submilli/sdk` 0.1.2). Use the workspace lockfile
and source exports while Pi is unpublished.

- Require a workspace supporting External Channels and typed learner proposals.
  Release `v0.1.60` predates these features.
- Use `agents({ baseURL, token, space, channel })` from `@submilli/sdk` as the
  backend of `createSubmilliExtension` from `@submilli/pi`. Connect to the Agents
  workspace directly. Skip Runtime Server, Blueprint and CLI setup.
- Bind `external_controller` to the caller on that Channel, even for admins.
  Keep the token and tool handlers in the trusted application. Grant
  `tools.call` only for the operations the external Agent needs. Give its
  learner a separate model. Omit the subject's `model` and `model_settings`.
- Register only approved tools with schemas and contract versions. Use
  `toolAccess: "strict"` and return `structuredContent`. Preserve Pi permission
  hooks. Make side effects safe to retry.
- Start each new job with a fresh extension and Pi session. For trusted typed
  data plus an optional prompt, wrap backend `open` as in the example. Keep
  Pi’s delivery ID and tools. The extension’s `inputType` parses prompt text.
  It does not accept a top-level `input`.
- The first `session.prompt()` opens and pins before inference. Pi invokes a
  selected entry once. Never invoke it again from application code. Finish the
  job explicitly and record feedback separately. Preserve Agent and Channel
  system instructions or account for any host override during review.
- Review the cited executions, required tool contracts, Agent adoption and
  single input binding together. Require escalation before effects when the
  entire prompt or data falls outside a supported path. Recheck active bindings
  when instructions change. Trial results go to Pi’s model for review.
- Verify a fresh active `total` returns `7` with one lookup and zero model
  requests. A conflicting prompt must ask for clarification with zero lookups.
  Check unbound and incompatible inputs skip invocation. Stop on denial,
  exhausted budget or uncertain writes. Reconcile pending work before retrying.
