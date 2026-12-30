---
title: "Embed Pi with External Channels"
description: "Connect a TypeScript Pi application to Submilli Agents, review a learned order lookup and measure a fresh request with zero model calls."
slug: agents/embedded-pi
docType: tutorial
product: agents
sidebar:
  label: "Embed Pi with External Channels"
  order: 4
---

Your application takes an order ID and a short instruction. For order 42, `total`
should return `7` and `double` should return `14`. What if the instruction says
“total but do not look anything up”? The application should ask for clarification
before accessing the order.

You'll send all three requests through the same embedded Pi session code.
At first Pi's model writes a program. Once you approve and activate a matching
Function, Pi can return the answer locally without a model request. Agents runs
the code and checks permissions. Your application keeps the model loop, tool
handlers and credentials.

## Install the example

Use a disposable Agents workspace with an empty `support` Space, Space admin
access and one conversation model granted to the Space for learning. The
customer model is a local test provider that counts requests. A real learner
uses your configured provider and can incur charges.

Use a workspace with External Channels, learner proposals for typed inputs and
atomic document apply. This guide was tested on Agents development build
`f48695ab`. The earlier release `v0.1.60` lacks External Channels.

Use the tested Node 24.14.1 with Pi 1.10.0, Git, npm, curl and jq.
While `@submilli/pi`
0.1.0 is unpublished, use the [TypeScript workspace](https://github.com/submilli/submilli-typescript/tree/main/packages/pi)
with its lockfile and `submilli-source` exports. The example uses
`@submilli/sdk` 0.1.2 for the HTTP transport directly to Agents. You don't
need a separate Submilli Server, Blueprint or Runtime token.

```sh
git clone https://github.com/submilli/submilli-typescript.git
cd submilli-typescript
npm ci --ignore-scripts --no-audit --no-fund --workspace @submilli/pi --workspace @submilli/sdk
```

## Give the application access

Set `AGENTS_URL` to your workspace base URL without a trailing slash.
Use a Space admin's [bearer token](/docs/agents/reference/api/#authentication-and-error-responses)
in `ADMIN_TOKEN` for administrative actions. Keep it in a shell variable and leave
it unexported so Pi only receives the controller token. Start with a new Space so no previous
binding, session or proposal affects the results.

Save the following as `orders.yaml`. Revision `"0"` prevents overwriting an
existing resource. Apply it as a user so the external Agent gets a companion
learner by default. Omit `model` and `model_settings` on the Agent. The Space
model belongs to the learner.

```yaml title="orders.yaml"
apiVersion: agents.submilli.ai/v1
kind: Agent
metadata: { space: support, name: orders }
status: { revision: "0" }
spec:
  type: external
  instructions: Return just the order total for total or twice it for double. Otherwise ask.
  root: { per_session: { size: 1Mi } }
  permissions:
    default: deny
    main:
      - { capability: tools.call, action: allow, filter: 'tool == "lookup"' }
---
apiVersion: agents.submilli.ai/v1
kind: Channel
metadata: { space: support, name: orders }
status: { revision: "0" }
spec:
  external:
    agent: orders
    inputs:
      check_order:
        schema:
          type: object
          required: [id]
          properties: { id: { type: string } }
      list_orders:
        schema:
          type: object
          required: [limit]
          properties: { limit: { type: integer } }
---
apiVersion: agents.submilli.ai/v1
kind: ServiceAccount
metadata: { space: support, name: order-harness }
status: { revision: "0" }
spec: {}
---
apiVersion: agents.submilli.ai/v1
kind: SpaceRoleBinding
metadata: { space: support, name: order-harness }
status: { revision: "0" }
spec:
  service_account: order-harness
  role: external_controller
  channel: orders
```

Both inputs start unbound. YAML documents apply independently. Stop if any of
the four results lacks `applied` or reports invalid resources. Resolve any
conflicts before continuing. Verify that `orders-learner` has its own model
before issuing a short-lived token.

```sh
export AGENTS_URL
space="$AGENTS_URL/v1/spaces/support"
curl -fsS -H "Authorization: Bearer $ADMIN_TOKEN" -H 'Content-Type: application/yaml' \
  --data-binary @orders.yaml "$AGENTS_URL/v1/documents" | jq .
curl -fsS -H "Authorization: Bearer $ADMIN_TOKEN" \
  "$space/resources/agents/orders-learner" | jq '.spec | {type, model}'
```

```sh
tokens="$space/service-accounts/order-harness/tokens"
issued=$(curl -fsS -H "Authorization: Bearer $ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"pi-example","expires_in_days":1}' "$tokens")
token_id=$(printf '%s' "$issued" | jq -er .id)
AGENTS_TOKEN=$(printf '%s' "$issued" | jq -er .token)
export AGENTS_TOKEN
unset issued
```

Treat the controller token like a password. The Channel grant is required even for admins. Only the opener with the live
grant can control or assess its sessions. A human admin signed into the Console
cannot inspect this service account's private sessions. To explore **Activity**
by Channel and input, run as the same user with an explicit controller binding
and session list access. For the service account, inspect the session over HTTP.

## Open a session and run the first program

From the workspace root, define a shortcut for the public example and send a
fresh delivery. Save its ID to record feedback.

```sh
run_order() { node --conditions=submilli-source packages/pi/examples/orders.ts "$1"; }
first=$(run_order total)
printf '%s\n' "$first"
session_id=$(printf '%s' "$first" | jq -er .session)
```

```json
{"session":"01a2c269-7e17-75cb-bb26-4ef943c7711b","entry":{"kind":"unbound"},"disposition":null,"answer":"The total is 7","lookups":1,"modelCalls":2,"outcome":"success"}
```

Look at `packages/pi/examples/orders.ts` and the shared `runPi` helper in
`lookup.ts`. Each delivery creates a fresh extension and Pi session. This
excerpt shows how to pass trusted data separately from the text displayed in Pi.

```ts
import { agents } from "@submilli/sdk";
import { createSubmilliExtension } from "@submilli/pi";

const backend = agents({
  baseURL: process.env.AGENTS_URL!, token: process.env.AGENTS_TOKEN!,
  space: "support", channel: "orders",
});
const job = { input: { type: "check_order", data: { id: "42" } }, prompt: "total" };
const extension = createSubmilliExtension({
  backend: {
    ...backend,
    open({ prompt: _displayText, ...options }) {
      return backend.open({ ...options, ...job });
    },
  },
  allowTools: ["lookup", "notify"], toolAccess: "strict",
  contractVersions: { lookup: "v1", notify: "v1" },
});
```

1. Register the customer tools and extension in the Pi loader's `extensionFactories`.
   `lookup` takes `{id: string}` and returns a number via `structuredContent`.
   `notify` accepts an empty object and has no result schema. Both use version
   `v1`. The Agent only permits `lookup`. Strict access routes calls through
   Submilli and Pi's validation and permission hooks.
2. `session.prompt(JSON.stringify(job))` opens the Channel before inference.
   The wrapper preserves Pi's delivery ID and discovered tools. Agents validates
   and pins the input, prompt, instructions, declarations and compatible Functions.
   Opening runs no code and calls no model. Unknown types or malformed explicit
   data fail. A prompt alone has no entry. Use `inputType` only when you want
   Agents to try converting the prompt to a named schema.
3. By default Pi adds the rendered Agent and optional Channel instructions to
   its system prompt. The first message stays separate. With `systemPrompt: false`
   or a host override, the model may never see that context. Agents cannot
   detect the override. Check what the model actually receives before trusting
   a trial or proposing instruction changes.
4. Here the input is unbound. The first customer request submits TypeScript
   through `submilli__typescript__execute`. The program imports `@tools` and calls
   `tools.lookup({id: "42"})`. Agents suspends, Pi runs the handler locally and
   returns `7` by call ID, and Agents resumes. The second request writes the answer.
5. The extension reports activity. The application separately calls
   `session.finish(outcome, { idempotencyKey: "finish", customerModelRequests: modelCalls })`
   on the Agents session returned by `extension.getSession()`. A program return
   alone leaves the job open.

Inspect the execution, give the first answer a correction and send a second
request for the same data. The job succeeded, but the answer was too verbose.

```sh
curl -fsS -H "Authorization: Bearer $AGENTS_TOKEN" \
  "$AGENTS_URL/v1/sessions/$session_id/external" | jq '{executions, completion, tools}'
curl -fsS -H "Authorization: Bearer $AGENTS_TOKEN" -H 'Content-Type: application/json' \
  -d '{"verdict":"fail","reasons":"Only return the number."}' \
  "$AGENTS_URL/v1/console/sessions/$session_id/assessments"
run_order double
```

## Review the proposal

As a Space admin, run the learner now or wait for its schedule. Wait for its
session to close, then open **Learning → Proposals** and inspect the pending
change. A real learner may need more examples or choose different code.
The measured run used a scripted learner provider with the real Agents compiler
and proposal worker.

```sh
curl -fsS -X POST -H "Authorization: Bearer $ADMIN_TOKEN" \
  "$space/triggers/orders-learner/run"
```

Review these three changes together in the [proposal diff](/docs/agents/review-learned-functions/).

1. **Function** — `order-total` cites the two `check_order` sessions with their
   verified execution ordinals (`external_execution: 1` in each). The learner
   reads `external_evidence` and gives those citations to `check_function`.
   Only completed returns in successfully finished jobs qualify. Reports,
   outcomes and feedback give context. Agents verifies the executions and
   derives the minimal contracts used across all branches. Expect only
   `lookup` with its exact input schema, numeric output and version `v1`.
2. **Agent** — `spec.functions` on `orders` adds `order-total`, preserving the
   instructions, other Functions and permissions.
3. **Channel** — only `spec.external.inputs.check_order.function` changes to
   `order-total`. The schemas and unbound `list_orders` stay intact.

As the opening controller, issue the session GET above for each cited ID.
Match `external_execution` to `executions[].turn` and compare `result` with
`completion.outcome`. For the first delivery, also check the correction in the
earlier assessment POST response. The external session GET omits assessments.

Check the dry run and read the code. A schema match alone cannot establish
intent. This Function checks both the data and the **entire** optional prompt
before any lookup. The compiler cannot prove that a new instruction is safe.

```ts
import tools from "@tools";
import { escalate } from "submilli:functions";

export function run(job: {input: {id: string}, prompt?: string}): number {
  if (!job.input.id || (job.prompt !== "total" && job.prompt !== "double")) {
    escalate("Unsupported instructions");
  }
  const total = tools.lookup({id: job.input.id});
  return job.prompt === "double" ? 2 * total : total;
}
```

Approve only the reviewed changes. Wait for application to finish and check
the Function is on trial. A revision conflict can leave earlier steps applied.
Inspect current documents before retrying.

### Reproduce the fixture without waiting for a proposal

Skip this section if you approved a proposal. To test the exact code above
by hand in a fresh, unbound setup, save the source as `order-total.ts`.
Use the declaration from the session, removing its top-level description.
This creates a **manual** trial without learner citations. It demonstrates
execution and review, without demonstrating learning.

```sh
lookup=$(curl -fsS -H "Authorization: Bearer $AGENTS_TOKEN" \
  "$AGENTS_URL/v1/sessions/$session_id/external" | jq -ce '.tools[] | select(.name=="lookup") | del(.description)')
agent=$(curl -fsS -H "Authorization: Bearer $ADMIN_TOKEN" "$space/resources/agents/orders")
channel=$(curl -fsS -H "Authorization: Bearer $ADMIN_TOKEN" "$space/resources/channels/orders")
jq -n --rawfile source order-total.ts --argjson tool "$lookup" \
  --argjson agent "$agent" --argjson channel "$channel" \
  '{atomic:true, documents:[
    {apiVersion:"agents.submilli.ai/v1", kind:"Function", metadata:{space:"support",name:"order-total"},
      status:{revision:"0"}, spec:{description:"Return just the amount.",source:$source,external_tools:[$tool]}},
    ($agent | .spec.functions = ((.spec.functions // []) + ["order-total"])),
    ($channel | .spec.external.inputs.check_order.function = "order-total")
  ]}' > trial.json
curl -fsS -H "Authorization: Bearer $ADMIN_TOKEN" -H 'Content-Type: application/json' \
  --data-binary @trial.json "$AGENTS_URL/v1/documents?dry_run=true" | jq .
```

Inspect `trial.json` and the dry run. Check that all three outcomes show
`applied` and the Agent and Channel are valid. The file preserves the revisions
you read and requires a new Function. Apply that same file atomically so a
conflict cannot bind another writer’s Function.

```sh
curl -fsS -H "Authorization: Bearer $ADMIN_TOKEN" -H 'Content-Type: application/json' \
  --data-binary @trial.json "$AGENTS_URL/v1/documents" | \
  jq -e 'if length == 3 and all(.[]; .applied != null) then . else error(tostring) end'
```

Stop on any error or rejected outcome. Re-read the resources and review the
changes again before retrying.

## Review trials and activate the same revision

```sh
run_order total
run_order double
run_order total
```

A selected entry includes its name, revision and stage. Before inference the
extension explicitly calls `invokeEntry` once on the pinned session, which
sends [`POST /v1/sessions/{id}/external/entry`](/docs/agents/reference/api/#external-channel-sessions)
with the current sequence and a stable idempotency key. Don't invoke it again
in your application. At trial, Pi gives the result and callback summary to its
model in the same session. Look for `review`, one lookup and one model request
per trial. Check the answers are `7`, `14` and `7` on the same revision.

The learner's playbook calls for at least three successful trials, no failures,
fallbacks or failed assessments on the revision, and no unresolved review issues.
Run the learner again to let it inspect statistics and activate the reviewed
revision without another approval. Agents checks authority, state and revision.
The trial threshold is learner guidance.

Activating the same active revision again leaves it unchanged.

For a manual trial, a Space admin can inspect the statistics and activate the
exact revision seen in those trials. Compare the revision before continuing.

```sh
curl -fsS -H "Authorization: Bearer $ADMIN_TOKEN" \
  "$space/resources/functions/order-total" | jq .status
```

If the reviewed trial revision was `1`, use the following request. Substitute
your reviewed revision if different. On a conflict, review the new revision.

```sh
curl -fsS -H "Authorization: Bearer $ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"revision":"1"}' "$space/functions/order-total/activate"
```

## Verify a fresh delivery

After the Function is active, send the same request and then change its intent.

```sh
run_order total
run_order conflict
```

```json
{"session":"01a2c269-977e-770f-8e33-919a701a9529","entry":{"kind":"selected","name":"order-total","revision":"1","stage":"active"},"disposition":"returned","answer":"7","lookups":1,"modelCalls":0,"outcome":"success"}
```

```json
{"session":"01a2c269-a565-719b-a1b5-5cb6dd485b90","entry":{"kind":"selected","name":"order-total","revision":"1","stage":"active"},"disposition":"escalated","answer":"Please clarify.","lookups":0,"modelCalls":1,"outcome":"inconclusive"}
```

Session IDs will differ. The first job used one local lookup and zero customer
model requests. Pi recorded the task, entry, nested lookup and local answer
in its native conversation. This demo discards that conversation on exit.
Agents retains the opening request, executions and reports. No Agents
conversation model ran. The deterministic
Function and tool use no nested inference. Learner requests are separate.
For `conflict`, the same data came with “total but do not look anything up”.
The Function escalated before lookup and Pi's model asked for clarification.

Try the other cases with `run_order` followed by the case name.

| Case | What happens | Lookups | Customer model requests |
| --- | --- | ---: | ---: |
| `double` | The same Function returns `14` | 1 | 0 |
| `unrelated` | Changing `notify` to v2 still returns `7` | 1 | 0 |
| `missing` | Absent prompt escalates before lookup | 0 | 1 |
| `list` | `list_orders` is unbound, so Pi asks for clarification | 0 | 1 |
| `incompatible` | `lookup` v2 skips entry invocation and Pi asks for clarification | 0 | 1 |
| `denied` | Pi blocks the lookup and stops | 0 | 0 |

## Troubleshooting and cleanup

- **No entry.** Check the input name, binding and Agent adoption. Compare the
  required tool name, input schema, output schema including absence, and
  contract version. A compatibility miss counts as no invocation. Start a
  fresh session after any edit.
- **No access or proposal.** Check the opener and live Channel grant. Verify
  the learner has a model and the training sessions finished successfully.
  Group evidence by Agent, Channel, input and schema.
- **Changed instructions.** Edits leave bindings active. Before changing the
  job, permitted effects or prompt interpretation, review every affected
  binding. Unbind unsafe entries first. Source or required contract changes
  restart trial.
- **Interrupted delivery.** The demo uses an in-memory Pi transcript. For real
  work, persist it with Pi's `SessionManager` and reopen the same branch.
  Keep stable operation keys across retries. Callbacks can repeat. Deduplicate
  writes by durable business key and reconcile uncertain results before retrying.
  Never bypass a denial or exhausted budget by switching to a model.
- **Data handling.** Agents receives the task, declarations, submitted programs,
  callback arguments and structured results, reports, outcomes and feedback.
  Pi can retain arguments and results. A customer provider sees Pi context
  during inference and the learner provider sees evidence during learning.
  Keep credentials and private handler details out of those inputs.

Revoke the example token, then remove the disposable Space's example resources
through the Console. Unbind `check_order` before removing `order-total`.
Remove the example Channel, controller binding, service account, Agent and its
learner resources. Closed sessions may remain under the workspace's retention
policy. Delete the local example files when finished.

```sh
curl -fsS -X DELETE -H "Authorization: Bearer $ADMIN_TOKEN" "$tokens/$token_id"
unset AGENTS_TOKEN ADMIN_TOKEN AGENTS_URL
```
