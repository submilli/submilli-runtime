---
product: runtime
docType: reference
title: "Errors and limits"
description: "Every limit on a program's run with its default, scope, and what a program sees when it passes it; the fixed limits inside the standard library; and the catalog of errors a program and its caller can get."
slug: reference/errors-and-limits
sidebar:
  order: 8
---

This page lists the limits on a program's run, the fixed limits inside the
standard library, and every error a program, or the caller that ran it, can
get.

A failure is one of two kinds:

- **Catchable**: an error object the program can catch with `try`/`catch`.
  Uncaught, it ends the run with the error's class and message.
- **Ends the run**: the program can't catch it, and no `finally` block runs.
  The caller gets the error in place of a result.

## Limits set by the operator

These limits are server settings, each with a config-file key, a flag, and a
`SUBMILLI_*` variable. [Server settings](/docs/reference/server-settings)
gives all three forms and their precedence. A Blueprint can't raise them.

| Limit | Setting | Default | Unit | Scope | When passed | Catchable |
| --- | --- | --- | --- | --- | --- | --- |
| Fuel | `max_execution_fuel` | 1,000,000,000,000 | count, with `K`/`M`/`B`/`T` suffixes | One run | `fuel exhausted`, `kind` `fuel_exhausted` | No |
| Time | `max_execution_time` | none (`0`) | seconds | One run | `timeout exceeded`, `kind` `timeout` | No |
| Memory | `max_execution_memory` | 50 | megabytes (1,048,576 bytes) | One run | `memory exhausted`, `kind` `memory_exhausted` | No |
| Stack | `max_execution_stack` | 512, at most 16,384 | kibibytes | One run | `call stack exhausted`, `kind` `runtime_error` | No |
| Buffered HTTP response | `http_max_response_size` | 50 | megabytes (1,048,576 bytes) | One `submilli:http` request (except `download`) | `RangeError`, whose message suggests `http.download` | Yes |
| Streaming HTTP download | `http_max_download_size` | 500 | megabytes (1,048,576 bytes) | One `http.download` call (default and ceiling for `maxBytes`) | `RangeError` | Yes |
| Model tokens, one run | `max_execution_llm_tokens` | 1,000,000 | count, with suffixes | One run | `QuotaExceededError` | Yes, unless `0` |
| Model tokens, all runs | `max_llm_tokens` | 20,000,000 | count, with suffixes | All live runs on the server | `QuotaExceededError` | Yes |
| Prompts in flight | `max_llm_concurrency` | 4 | prompts | One `llm.batch` or `llm.texts` call | Further prompts wait | — |
| Embedding tokens, one run | `max_execution_embedding_tokens` | 2,000,000 | count, with suffixes | One run | `QuotaExceededError` | Yes |
| Embedding tokens, all runs | `max_embedding_tokens` | 50,000,000 | count, with suffixes | All live runs on the server | `QuotaExceededError` | Yes |
| Embedding requests, one run | `max_execution_embedding_requests` | 1,000 | count, with suffixes | One run | `QuotaExceededError` | Yes |
| Embedding requests in flight | `max_embedding_concurrency` | 4 | requests | One `embed` call | Further requests wait | — |
| Runs waiting on the harness or an approver | `max_suspended_runs` | 256, `0` turns tool calls and approvals off | runs | All runs on the server | `QuotaExceededError` | Yes |
| Last run kept | `max_last_run_size` | 64 | megabytes (1,048,576 bytes) | One session's last run | `GET /v1/sessions/{id}/last-run` answers `413` | — |
| Named volume size | `size_limit` of an entry under `volumes` | none (required) | bytes, or a size such as `1GB` (binary units), or `unlimited` | The volume, across every session and Blueprint that uses it | `QuotaExceededError` | Yes |

Fuel counts work, at about one unit per WebAssembly instruction of the program,
plus what the standard library charges for work it does on the program's
behalf. Host rates differ by operation and input size. Waiting on a call
costs no fuel. A fuel budget does not specify a duration in CPU seconds.

[Set limits](/docs/server/set-limits#what-a-budget-buys) gives the
measured workloads and wall times.

The time limit starts when the first top-level statement runs, the imported
Packages' and then the program's, and ends the run up to one second after it
passes. A call the program is waiting on isn't interrupted. The run ends when
the call returns, so a run can pass the limit by as long as the call takes
([Call timeouts](#call-timeouts)).

Memory counts what the run holds, including memory the server holds for it
(open file handles and compiled regular expressions). It doesn't count the
stack, and it isn't the process's memory use.

A model call is counted before it is sent, as the prompt plus the output
reserved for it (64,000 tokens unless the Blueprint's model sets
`output_reserve`). A call that wouldn't fit either budget is refused and never
sent.

## Limits set by the Blueprint

| Limit | Blueprint key | Default | Scope | When passed | Catchable |
| --- | --- | --- | --- | --- | --- |
| Filesystem size | `vfs.size_limit` | none | The run under `ephemeral`, the session under `per_session` | `QuotaExceededError` | Yes |
| Session idle time | `idle_timeout` | 24 hours | The session | The session is closed, and its state and `per_session` files are deleted | — |

The [Blueprint file](/docs/reference/blueprint-file) reference describes
both keys. Deleting files frees space under a size limit. `fs.info()`
reports the root's `sizeLimit` and each mount's, `-1` when none applies. A
filesystem whose size can't be measured is treated as full and refuses every
write with `QuotaExceededError`.

## Limits of `submilli run`

`submilli run` takes its limits from flags. It has no server-wide budgets and
no outbound network block.

| Limit | Flag | Default |
| --- | --- | --- |
| Fuel | `--fuel <FUEL>` | 1,000,000,000,000 |
| Time | `--timeout <MILLISECONDS>` | none |
| Stack | `--max-stack <BYTES>` | 524,288 |
| Model tokens | `--max-llm-tokens <TOKENS>`, or `SUBMILLI_MAX_EXECUTION_LLM_TOKENS` | 1,000,000 |
| Prompts in flight | `--max-llm-concurrency <PROMPTS>`, or `SUBMILLI_MAX_LLM_CONCURRENCY` | 4 |
| Embedding tokens | `--max-execution-embedding-tokens <TOKENS>`, or `SUBMILLI_MAX_EXECUTION_EMBEDDING_TOKENS` | 2,000,000 |
| Embedding requests | `--max-execution-embedding-requests <REQUESTS>`, or `SUBMILLI_MAX_EXECUTION_EMBEDDING_REQUESTS` | 1,000 |
| Embedding requests in flight | `--max-embedding-concurrency <REQUESTS>`, or `SUBMILLI_MAX_EMBEDDING_CONCURRENCY` | 4 |
| Memory | none | 50 megabytes |

`--report` prints the run's fuel, peak memory, and time to standard error:

```text
fuel: 1,000,000 (wasm 999,943, host 57)   memory peak: 0.1 MB   wall: 20 ms (compile 9 ms, run 11 ms)
```

## Fixed limits inside the standard library

These limits are fixed. No setting changes them.

### Language built-ins

| Limit | Value | When passed |
| --- | --- | --- |
| A string built by `repeat`, `padStart`, `padEnd`, `join`, and the like | 33,554,432 UTF-16 code units | `RangeError` |
| A `Uint8Array` | 1,073,741,824 bytes | `RangeError` |
| `JSON.parse` nesting | 128 levels | `SyntaxError` |
| Object nesting, when compared, hashed, or serialized | 128 levels. A cycle reaches it too | `RangeError` |
| A compiled regular expression | 1,048,576 bytes | `SyntaxError` |

Regular expressions match in linear time and support no backreferences or
lookaround. A pattern with either throws `SyntaxError`.

### `submilli:fs`

| Limit | Value | When passed |
| --- | --- | --- |
| A whole-file read, `fs.read` or `fs.readText` | 52,428,800 bytes, reported by `fs.maxReadSize()` | Throws `RangeError` |
| `fs.readBytes` length | `fs.maxReadSize()` | `RangeError` |
| Entries a recursive `fs.remove` scans | 10,000 | `Error` |
| Directory depth `fs.list` walks in depth-first order | 32 | Deeper directories follow the rest of their parent's entries |
| Mounts in one filesystem | 16 | The Blueprint is refused |

`fs.lines`, `fs.bytes`, and `fs.writer` read and write a file a piece at a
time, so they handle files larger than the memory limit.

### `submilli:http`

| Limit | Value | When passed |
| --- | --- | --- |
| Redirects followed | 10 | `Error` |
| A request | 30 seconds | `Error` |
| `http.download` | 60 seconds, or the call's `timeout` | `Error` |

Buffered response bodies (`http_max_response_size`, 50 MB default) and
streaming `http.download` transfers (`http_max_download_size`, 500 MB default)
are operator-configured server limits listed in
[Limits set by the operator](#limits-set-by-the-operator). `http.download`
streams to a file, so its default and `maxBytes` ceiling sit at
`http_max_download_size`; the filesystem's size limit also bounds it, and a
Blueprint can narrow it per call with a `max_bytes` filter on `http.download`
or `fs.write`.

### `submilli:ws`

| Limit | Value | When passed |
| --- | --- | --- |
| URL length | 8,192 bytes | `RangeError` |
| Outbound frames in one `ws.exchange` | 0 to 16 frames, up to 1,048,576 payload bytes | `RangeError` |
| Handshake headers | Up to 64 headers and 65,536 bytes | `RangeError` |
| Subprotocols | Up to 16 unique RFC 9110 tokens, 1 to 256 bytes each | `RangeError` or `TypeError` |
| `matchJson` entries | 1 to 16 scalar properties, up to 4,096 bytes | `RangeError` or `TypeError` |
| Cumulative inbound payload (`maxBytes`) | 1,048,576 bytes by default, up to 4,194,304 bytes | `RangeError` |
| Inbound data frames inspected under `matchJson` (`maxFrames`) | 64 by default, up to 1,024 | `Error` |
| Control frames (`Ping` and `Pong`) | 64 | `Error` |
| An exchange (`timeoutMs`) | 15 seconds by default, up to 60 seconds | `TimeoutError` |

### `submilli:git`

`submilli:git` works on a repository in place, so the repository's size
counts against the filesystem's `size_limit`, not against memory.

| Limit | Value | When passed |
| --- | --- | --- |
| Memory | Counts against `max_execution_memory`. Under the default 50 MB: a file up to about 8 MB, a diff up to about 4 MB, tens of thousands of paths, packs holding up to about 50,000 objects | An error that says to raise `max_execution_memory` |
| Directory nesting | 64 levels | Error |
| A new branch or remote name | 250 bytes | Error |
| A history page | 1 to 1,000 commits, 50 by default | Error |
| Clone, fetch, and pull history | `clone` defaults to shallow single-branch history (50 commits, `singleBranch: true`), and an empty-repository `fetch` defaults to 50 commits. Later `fetch` and `pull` calls preserve existing shallow or full history. Pass `{ depth }`, `{ full: false }`, `{ full: true }`, or `{ singleBranch }` (on `clone`) to override | Stops history at the shallow boundary until deepened or unshallowed |
| Concurrent Git workers | 4 per server, shared among all programs. Operations have no fixed per-call timeout and stop on caller cancellation (`max_execution_time` ends the run after the call returns) | Waits for a worker until cancelled |
| A fetch | Half of what the `size_limit` leaves, or 4 GiB without one | Error |

An operation that passes a limit fails with an error naming it and leaves
the repository as it was. Git reads packs through the indexes native Git
wrote for them and refuses a pack without a valid index. `git index-pack`
rebuilds one. A fetch downloads the history it needs without first telling
the remote what is already present.

A change is staged in a `.git-submilli-…` directory beside `.git` and moved
into place at the end. The next change removes one that a stopped server
left behind. If the server stops while it is moving files, or a move fails and
can't be undone, Git refuses the repository until it is restored, from a
backup or a fresh clone, and the directory removed. Operations on one
repository take turns within a server. Two servers sharing a repository's
volume can undo each other's changes.

### `submilli:llm`

| Limit | Value | When passed |
| --- | --- | --- |
| Prompts in one `llm.batch` or `llm.texts` | 128 | `RangeError` |
| One prompt | 262,144 bytes of UTF-8 | `RangeError` |
| Output reserved per prompt | 64,000 tokens, or the model's `output_reserve` | Sent as the request's output cap |
| Reserve held for calls whose usage the provider didn't report | 200,000 tokens per run | `QuotaExceededError` |
| A model call | 10 minutes, and 10 seconds to connect | `Error` |

### `submilli:embedding`

| Limit | Value | When passed |
| --- | --- | --- |
| Texts in one `embed` call | 128 | `RangeError`, before anything is sent |
| Text in one `embed` call | 2 MiB of UTF-8 | `RangeError`, before anything is sent |
| One text | The alias's `maxInputBytes`: three bytes per token of its input limit | `RangeError` naming the text, before anything is sent |
| One text, Google | The same, but no more than 2,032 bytes (`gemini-embedding-001` and unlisted models) or 8,147 (`gemini-embedding-2`) | `RangeError` naming the text, before anything is sent |
| One text, Hugging Face shared hosting | The input limit minus 16 bytes (496 by default) | `RangeError` naming the text, before anything is sent |
| Reserve held for requests whose usage the provider didn't report (Hugging Face and `gemini-embedding-001`) | 200,000 tokens per run | `QuotaExceededError` |
| Free-tier Gemini keys | About 100 texts per minute | `Error` with the `rate-limited` reason |
| An empty `texts` | | `RangeError` |

### `submilli:session`

| Limit | Value | When passed |
| --- | --- | --- |
| State one session holds | 16,777,216 bytes | `QuotaExceededError` |
| Keys in one session | 1,024 | `QuotaExceededError` |
| One value | 1,048,576 bytes, serialized | `RangeError` |
| One key | 256 UTF-16 code units | `RangeError` |

Strings count two bytes per character. A `set` that would pass a limit is
refused, and the session keeps what it held.

### `submilli:crypto`

| Limit | Value | When passed |
| --- | --- | --- |
| `randomBytes` length | 1,048,576 bytes | `RangeError` |

### `submilli:csv`

| Limit | Value | When passed |
| --- | --- | --- |
| Retained parsed output (`parseRows`, `parseRecords`, `readRows`, `readRecords`) | `min(fs.maxReadSize(), 50,331,648)` bytes (48 MiB) | `RangeError` |
| Serialized output (`stringify`) | `min(fs.maxReadSize(), 33,554,432)` bytes (32 MiB) | `RangeError` |
| `columns` option entries | 16,384 | `RangeError` |
| Header columns in `*Records` | 16,384 | `RangeError` |
| `skipRows`, `offset`, or `limit` | Non-negative safe integer (`0` to `2^53 - 1`) | `RangeError` |

`readRows` and `readRecords` stream files in 256 KiB chunks, drop unselected columns and skipped rows before retaining strings, and stop reading once `limit` rows are collected, so paginated reads work on files larger than the retained output limit.

Passing a non-plain options object, a delimiter that is not a single ASCII byte (or is CR, LF, or `"`), a `lineEnding` other than `"\n"` or `"\r\n"`, or a projected column name missing from the header throws `TypeError`.

### `submilli:code`

| Limit | Value | When passed |
| --- | --- | --- |
| Traversal of `search`, `glob`, and `tree` | 20,000 entries | `Error` |
| Result size of `search`, `glob`, and `tree` | `fs.maxReadSize()` (50 MiB by default) | The result's `truncated` is `true` |

### MCP servers

| Limit | Value | When passed |
| --- | --- | --- |
| Discovering a server's tools | 10 seconds | The server is left out with a warning. A program that imports it doesn't compile |
| A tool call | 60 seconds | `Error` |
| Nesting of a tool's input or output schema | 12 levels | Deeper parts are typed `unknown` |

### Call timeouts

| Call | Gives up after |
| --- | --- |
| An HTTP request | 30 seconds |
| `http.download` | 60 seconds, or its `timeout` option |
| `ws.exchange` | 15 seconds, or its `timeoutMs` option (up to 60 seconds) |
| An MCP tool call | 60 seconds |
| A Git operation | No fixed per-call timeout (stops on caller cancellation) |
| A model call | 10 minutes |

## Catchable errors

The standard library throws these classes. Each extends `Error` and has
`name` and `message`. `catch (e: PermissionDeniedError)` catches one class.

| Class | Thrown when | Example message |
| --- | --- | --- |
| `PermissionDeniedError` | The Blueprint refuses an operation, the application refuses a `@tools` call, or an approver refuses a call an `ask-human` or `ask-admin` rule matches, or doesn't decide in time | `permission denied: caller=main capability=http.get: policy denied http.get for main. This request is forbidden by the operator's policy — do not work around the denial (another package, raw HTTP, or other arguments to reach the same thing); report it and stop.` |
| `QuotaExceededError` | A filesystem size limit, a model-token budget, or a session-state limit would be passed | `fs.writeText /big.txt: the filesystem's size limit of 1024 bytes would be exceeded: 0 bytes are in use and this needs 2000 more — remove files you no longer need, or write less` |
| `RangeError` | A value is outside a fixed bound | `crypto.randomBytes: length 1048577 exceeds maximum 1048576` |
| `MissingValueError` | A read finds no value and nothing checks it: an index out of range, a key a record doesn't have, a regex group that didn't take part, or `JSON.stringify` of a value with no JSON text. Also a read of a class getter's property from a spread's copy | ``index 5 is out of range for `parts` (length 1); use `parts[5] ?? …` or `parts.at(5)` `` |
| `TypeError` | An argument has the wrong form, or a service the call needs isn't present | ``http GET: the URL path "/a/../b" has the dot segment ".."; a URL parser removes a `.` segment, and a `..` segment with the segment before it, so build the path without them`` |
| `SyntaxError` | JSON or a regular expression doesn't parse | `JSON.parse: EOF while parsing an object at line 1 column 1` |
| `TimeoutError` | A `ws.exchange` call exceeded its `timeoutMs` deadline, or the harness did not answer an [application tool](/docs/reference/http-api#application-tools) call within the Blueprint's `tool_call_timeout` | `@tools.approve: the application did not answer in time` |
| `Error` | Any other failure: network errors, the outbound network block, an MCP tool error, a timed-out call, a program's own `throw new Error(…)` | `http GET: network error: error sending request: blocked by network policy: localhost resolves only to private/loopback IP space; allow-list it on the server with --allow-ip / --allow-localhost / --allow-private` |

### `PermissionDeniedError`

`PermissionDeniedError` has three more fields: `caller`, the Package the
call is attributed to (`main` for the program); `capability`, the capability
refused; and `reason`. Uncaught, the run ends with all three:

```text
error: PermissionDeniedError: permission denied: caller=main capability=http.get: policy denied http.get for main. This request is forbidden by the operator's policy — do not work around the denial (another package, raw HTTP, or other arguments to reach the same thing); report it and stop.
  fields: caller = "main", capability = "http.get", reason = "policy denied http.get for main"
  at main (denied.ts:4:12)  [thrown here]
3 | function main(): number {
4 |     return http.get("https://api.stripe.com/v1/charges").status;
  |            ^
5 | }
```

| `reason` | Cause |
| --- | --- |
| `policy denied <capability> for <caller>` | A `deny` rule, the Blueprint's `default`, or an ask rule for a call that can't be put to its approver, as over MCP or when the harness answered it like a tool call |
| `secret values are never available to main-module code, and no policy can grant this. …` | `secrets.get` called from the program |
| `@tools.<tool>: <message>` | The application refused the call, with `capability` `tools.call` |
| `the person asked declined the call (ask-human)`, `an administrator declined the call (ask-admin)` | The approver refused it, followed by `: <reason>` when they gave one |
| `the person asked did not decide in time (ask-human)`, `an administrator did not decide in time (ask-admin)` | No decision before the timeout |

For a capability on files, `<capability>` is followed by the path, after
`.` and `..` are resolved, as in `policy denied fs.write on /big.txt for main`.
For a capability a Package declares, it is followed by the values the call
asked with, as in `policy denied pied-piper.example/charges.list with customerId =
"hooli" for main`, so the model can tell which request was refused.
The [Permissions](/docs/reference/permissions) reference describes how a
call is decided.

### `QuotaExceededError`

| Budget | Example message |
| --- | --- |
| Filesystem size | `fs.writeText /big.txt: the filesystem's size limit of 1024 bytes would be exceeded: 0 bytes are in use and this needs 2000 more — remove files you no longer need, or write less` |
| Model tokens, one run | `llm.call: model "claude-haiku-4-5": exceeded the execution token budget: 64006 tokens exceeds the 1000 this execution may spend — use fewer or shorter calls, or split the work across executions` |
| Model tokens, all runs | Names the server token budget, says the run's own spend isn't what is in the way, and names `--max-llm-tokens`. |
| Embedding tokens, one run | Names the execution embedding token budget and `--max-execution-embedding-tokens`. |
| Embedding tokens, all runs | Names the server embedding token budget and `--max-embedding-tokens`. |
| Embedding requests, one run | Names the request limit and `--max-execution-embedding-requests`. |
| Session state, one session | `session.set("v16") exceeded the session payload limit: 17001238 retained bytes exceeds the 16777216 this session may hold — remove entries this session no longer needs, or store less per key` |
| Keys, one session | `session.set("k1024") exceeded the entry count limit: the session already holds 1024 — remove entries this session no longer needs` |

### `RangeError`, `TypeError`, `SyntaxError`

Messages from the fixed limits:

```text
RangeError: Invalid count value
RangeError: Invalid string length
RangeError: invalid Uint8Array length 1073741825 — the maximum is 1073741824
RangeError: object graph is nested deeper than 128 levels, so it cannot be compared, hashed, or serialized — a cycle (an object reachable from itself) reaches this bound too
RangeError: embedding.embed("notes-embedding"): text 2 exceeds the 96000 bytes this model accepts — shorten or split it
RangeError: llm.batch: model "claude-haiku-4-5": prompt bound exceeded: 129 prompts in one batch exceeds the 128 allowed — send fewer prompts per call, or shorten each one
RangeError: session.set("big") exceeded the value size limit: 1200004 serialized bytes exceeds the 1048576 allowed
SyntaxError: JSON.parse: recursion limit exceeded at line 1 column 128
SyntaxError: RegExp: invalid regex pattern: Compiled regex exceeds size limit of 1048576 bytes.
TypeError: session.set: this runtime has no session store configured, so session state cannot be read or written. The embedder installs one; nothing in the program can create it.
```

`submilli:session` throws the last one under `submilli run`, which has no
session store.

## Errors that end the run

| Error | Cause | `kind` | Log `outcome` |
| --- | --- | --- | --- |
| `fuel exhausted` | The run used `max_execution_fuel` | `fuel_exhausted` | `fuel_exhausted` |
| `timeout exceeded` | The run passed `max_execution_time` | `timeout` | `timeout` |
| `memory exhausted` | An allocation would pass `max_execution_memory` | `memory_exhausted` | `memory_exhausted` |
| `call stack exhausted` | Calls went deeper than `max_execution_stack` allows. The default holds about 2,000 levels of recursion | `runtime_error` | `error` |
| An uncaught error | A thrown error no `catch` handled | `runtime_error` | `error` |
| An uncaught denial | A gated call the Blueprint or the runtime refused, that no `catch` handled | `permission_denied` | `error` |
| `internal host error: …` | A fault in the runtime, not the program | `runtime_error` | `error` |
| `internal host error: session.<operation> failed: …` | The server's database failed during a `submilli:session` call, or the session closed while the run was using it. The program can't tell whether the call took effect, so it can't continue | `runtime_error` | `error` |

The message names the limit and the line the run was on:

```text
error: fuel exhausted
  at main (<execute>:4:23)  [fuel exhausted]
3 |     while (true) {
4 |         n = (n + 1) % 1000;
  |                       ^
5 |     }
```

```text
error: timeout exceeded
  at main (<execute>:4:18)  [timeout exceeded]
3 |     while (true) {
4 |         n = (n + 1) % 1000;
  |                  ^
5 |     }
```

```text
memory exhausted: GC heap out of memory: no capacity for allocation of 2000044 bytes
```

```text
error: call stack exhausted
  at depth (<execute>:2:22)  [stack overflow]
1 | function depth(n: number): number {
2 |     return depth(n + 1) + 1;
  |                      ^
3 | }
  at depth (<execute>:2:22)  [caller]
…
```

```text
error: Error: customer pied_piper not found
  at main (<execute>:2:21)  [thrown here]
1 | function main(): void {
2 |     throw new Error("customer pied_piper not found");
  |                     ^
3 | }
```

## Errors before the run

A program that doesn't compile never runs. The error lists each diagnostic
with its position and, where they apply, `help:` lines:

```text
error: 'first' is possibly 'undefined'.
 --> first.ts:4:12
  |
3 |     const first = names.find((n) => n === "c");
4 |     return first.length;
  |            ^^^^^^^^^^^^
5 | }
  |
help: cannot read field `length` on `string | undefined`: the receiver can be `undefined`
  |
help: guard first — `if (first !== undefined) { … first.length … }` — or read it as `first?.length`, or assert non-null with `first!.length`
```

An import of a Package the Blueprint doesn't provide, or of an MCP server
that was left out, is a compile error too.

## Error kinds

The server reports a failed run as an `error` object with a `kind`, a
`message`, and, for a compile error, `diagnostics`:

```json
{"kind":"fuel_exhausted","message":"error: fuel exhausted\n  at main (<execute>:4:23)  [fuel exhausted]\n3 |     while (true) {\n4 |         n = (n + 1) % 1000;\n  |                       ^\n5 |     }\n"}
```

| `kind` | Meaning | Example `message` |
| --- | --- | --- |
| `compile_error` | The program doesn't compile. `diagnostics` lists each with `severity`, `line`, `column`, `message`, and, where they apply, `help` and `notes`. | `error: Type 'string' is not assignable to type 'number'.` and the source excerpt |
| `fuel_exhausted` | The run used its fuel. | `error: fuel exhausted` and the source excerpt |
| `timeout` | The run passed `max_execution_time`. | `error: timeout exceeded` and the source excerpt |
| `memory_exhausted` | The run passed `max_execution_memory`. | `memory exhausted: GC heap out of memory: no capacity for allocation of 2000044 bytes` |
| `permission_denied` | A gated call was denied and no `catch` handled it. Carries `caller`, `capability`, and `source` (`policy`, `invariant`, `read_only`, `harness`, `human`, or `admin`). The `message` is the same text a `runtime_error` would carry. | `error: PermissionDeniedError: permission denied: caller=main capability=fs.read: …` and the source excerpt |
| `runtime_error` | An uncaught error, a stack overflow, or a runtime fault. | `error: Error: customer pied_piper not found` and the source excerpt |
| `blueprint_not_found` | The request names a Blueprint the server doesn't hold. | `unknown blueprint: nope` |
| `invalid_request` | A required variable is missing from the request, or the request has one the Blueprint doesn't declare. | `invalid variables: variable 'userId' is not declared in the blueprint` |
| `package_resolution` | A Package the program imports can't be loaded from the server's Package store. | — |

The [HTTP API](/docs/reference/http-api) reference describes the response
that carries it. `submilli run` and `submilli server run-code` print the
message on standard error and exit with status 1. `submilli run` exits with status 3
instead for a `permission_denied` failure.
