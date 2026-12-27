---
product: runtime
docType: reference
title: "Standard library"
description: "Every submilli: module: what gates it, who may import it, the rules its functions share, Git's operations and limits, and each module's functions and types."
slug: reference/standard-library
sidebar:
  order: 6
---

This page describes what each `submilli:` module does, the capabilities
that gate it, and the rules its functions share, followed by every module's
functions and types. The globals that need no import, such as `Map`, `JSON`,
and `Temporal`, are on [Built-ins](/docs/reference/built-ins).

## Modules

| Module | What it does | Gated by |
| --- | --- | --- |
| `submilli:fs` | The program's filesystem: read, write, list, stat, move, copy, remove | `fs.*` |
| `submilli:http` | HTTP requests, and downloads into the filesystem | `http.<verb>`, `http.request`, `http.download` |
| `submilli:ws` | Single-shot WebSocket RPC exchanges | `ws.exchange` |
| `submilli:llm` | Model calls: `text`, `texts`, `call`, `batch`, `models` | `llm.call`; `fs.read` for files |
| `submilli:embedding` | Text embeddings: `embed`, `models` | `embedding.embed` |
| `submilli:session` | Key-value state that lasts for the session | `session.*` |
| `submilli:human` | `ask`: put one or more questions to a person and wait for text or choice answers | `human.ask` |
| `submilli:git` | Repositories in the filesystem: history, commits, branches, clone, fetch, pull, push | `git.open`, `git.read`, `git.write`, `git.init`, `git.clone`, `git.fetch`, `git.push`, `git.commit` |
| `submilli:code` | Numbered reads, search, glob, tree, anchored edits, and diffs over the program's files | `fs.read`, `fs.list`, `fs.stat`, `fs.write` |
| `submilli:csv` | RFC 4180 CSV parsing, streaming file reading, and serialization | `fs.read` for `readRows` and `readRecords`; nothing for `parseRows`, `parseRecords`, and `stringify` |
| `submilli:crypto` | SHA-256, SHA-512, HMAC-SHA-256, random bytes | Nothing |
| `submilli:url` | URL and query-string parsing and building | Nothing |
| `submilli:uuid` | UUID v4 and v7 | Nothing |
| `submilli:variables` | Immutable session configuration, for Packages | `variables.get` |
| `submilli:secrets` | A declared secret's value, for Packages | `secrets.get` |
| `submilli:cost` | `report`, for Packages: what a call to a paid service cost | `cost.report` |
| `submilli:security` | `check`, for Packages | The capability it names |
| `submilli:test` | `label` and `expectException`, for test files | Nothing |

`submilli:git` is available under a Blueprint with a `git` block. Each
capability's fields are on [Permissions](/docs/reference/permissions).

A module is imported by its name, as a namespace, a default, or by name:

```typescript
import * as http from "submilli:http";
import fs from "submilli:fs";
import { sha256 } from "submilli:crypto";
```

`submilli search` and `submilli docs` list the modules a program may import.
With `--blueprint`, they list only those the Blueprint lets it use.

## Rules for every module

- Calls are synchronous. Every function returns its result directly.
  `llm.texts` and `llm.batch` send their prompts concurrently and return
  when all are done.
- Paths are the program's own. `submilli:fs`, `submilli:code`,
  `submilli:git`, and `http.download` take paths in the program's
  filesystem, never the host's. A relative path resolves against the working
  directory, `fs.cwd()`.
- A denied call throws a catchable `PermissionDeniedError`. A filesystem
  or token budget a call would pass throws `QuotaExceededError`
  ([Errors and limits](/docs/reference/errors-and-limits)).

## HTTP requests

- HTTPS, unless the Blueprint sets `allow_insecure_http: true`.
- Redirects, up to 10, are each checked against the caller's rules before
  they are sent. A redirect to another origin drops the credential headers.
- A request times out after 30 seconds and a download after 60. A buffered
  response body is limited by `http_max_response_size` (50 MB by default), and
  a streaming download defaults to and is capped by `http_max_download_size`
  (500 MB by default; narrowable per call via `maxBytes`).
- On a server, hosts that resolve to private addresses are refused unless the
  server allows them ([Server settings](/docs/reference/server-settings)).

## WebSocket exchanges

- WSS, unless the Blueprint sets `allow_insecure_http: true`. Hosts covered by
  `auth_proxy` always require `wss://`, and `auth_proxy` rules never inject
  credentials into WebSocket handshakes.
- Handshake `3xx` responses fail and are never followed as redirects.
- An exchange connects, sends 0 to 16 frames, waits for the first inbound data
  frame (or the first JSON object matching `options.matchJson`), sends a normal
  close frame, and returns that reply. It defaults to a 15-second deadline (up
  to 60 seconds) and 1 MiB of cumulative inbound payload (up to 4 MiB).
- On a server, hosts that resolve to private addresses are refused under the
  same [outbound network policy](/docs/reference/server-settings#network) as
  `submilli:http`.

## Workspace tools

`submilli:code` works through the filesystem capabilities:

| Functions | Capabilities checked |
| --- | --- |
| `read`, `diffFiles` | `fs.read` on each file |
| `search`, `glob`, `tree` | `fs.list`, `fs.stat`, and `fs.read` for files searched and for ignore files |
| `edit`, `insertAt`, `applyPatch` | `fs.read`, then `fs.write` with `path`, `length` (the new size) and `diff` (the change as a unified diff) |
| `diffText` | None |


Traversal honors `.gitignore` and `.ignore` files and skips hidden entries.
An edit that fails writes nothing. One that succeeds replaces the file
atomically and returns the change as a unified diff.

## Git repositories

`submilli:git` works on Git repositories in the program's filesystem. The
Blueprint's `git` block sets the identity that authors every commit and the
`username` that pairs with the `GIT_TOKEN` secret for private remotes
([Allow Git](/docs/blueprints/allow-git)). `Repository.init`,
`Repository.clone`, and `Repository.open` return a `Repository`:

| Method | Capability | Behavior |
| --- | --- | --- |
| `Repository.init` | `git.init` | Creates the directory and refuses an existing repository. Does not require `git.open` |
| `Repository.clone` | `git.clone` | Shallow single-branch (50 commits, `singleBranch: true`) by default. Pass `{ depth }` to change the depth, `{ singleBranch: false }` to fetch all remote branches, or `{ full: true }` for full history of all branches (`branch` implies `singleBranch: true`). Needs no `git.init`, `git.open`, `git.fetch` or `fs.*` rule |
| `Repository.open`, constructor | `git.open` | Opens `path`'s `.git` directory. A denial is the same whether the repository exists. Checked again for the current caller on every later call |
| `status`, `log`, `diff`, `show`, `ls`, `branches`, `remotes` | `git.read` | Read only. `ls` lists one directory at a commit; `log` can start at a ref and keep only commits that changed one file |
| `add` | `git.write` | At most 10,000 paths per call, `.` selects the working tree, and deletions are staged |
| `commit` | `git.commit` (`branch` is the current branch) | Refuses an empty message, and an empty commit unless `allowEmpty` is true. Does not require `git.write` |
| `createBranch`, `switchBranch` | `git.write` | `createBranch` never overwrites an existing branch. `switchBranch` requires a clean working tree, untracked files included |
| `addRemote`, `setRemoteUrl` | `git.write` | HTTPS URLs only |
| `fetch` | `git.fetch` | Defaults to `origin`. With no branch, fetches every remote branch and checks each. Empty repositories default to 50 commits, and later calls preserve existing history unless `{ depth }`, `{ full: false }`, or `{ full: true }` is passed. Does not require `git.write` |
| `pull` | `git.fetch` | Fetches and fast-forwards the current branch, preserving existing shallow or full history unless `{ depth }`, `{ full: false }`, or `{ full: true }` is passed. Refuses divergence and a dirty working tree |
| `push` | `git.push` | Defaults to `origin` and the current branch. Fast-forward and new branches only; refuses detached `HEAD` and non-fast-forward updates |


A revision is `HEAD`, a branch or tag name, a full ref, or a full commit ID.
Remotes are `https://` URLs. Repositories created by standard Git work as
they are. Advanced layouts, such as linked worktrees, submodules, partial
clones, and SHA-256 object format, aren't supported.

| Limit | Value |
| --- | --- |
| Time per operation | No fixed per-call timeout (stops on caller cancellation) |
| Directory nesting | 64 levels |
| `log` page | Up to 1,000 commits, 50 by default |
| Memory | Counts against `max_execution_memory` |
| Files | Count against the filesystem's `size_limit` |

An operation that passes a limit throws and leaves the repository as it was.

## Model calls

`submilli:llm` sends prompts to the models the Blueprint declares
([Allow model calls](/docs/blueprints/allow-model-calls)):

| Form | Returns |
| --- | --- |
| `text(model, prompt, files?)` | A `Completion<string>`: `value` is the text |
| `texts(model, prompts)` | A `Completion<string>[]`, `result[i]` for `prompts[i]` |
| `call<T>(model, prompt, files?)` | A `Completion<T>`: `value` is a `T`, checked field by field against the response |
| `batch<T>(model, prompts)` | A `Completion<T>[]`, each response checked on its own |
| `models()` | The `Model`s this caller may call |

- A `Completion<T>` is `{ ok: true, value: T }` or `{ ok: false, reason, message }`,
  so a program checks `ok` before it reads `value`. A truncated text
  completion is `ok: false` with `reason: "truncated"` and still carries its
  partial `text`.
- The text forms send no schema: a program that wants structured output
  calls a typed form. The typed forms need `T`, written or supplied by the
  expected type: they send a JSON Schema for `T` and check the response
  against it. A response that is not JSON or doesn't match is
  `ok: false` with `reason: "invalid-output"`; its siblings in a batch are
  unaffected.
- `files` lists paths in the program's filesystem to send with the prompt:
  PDFs, images (PNG, JPEG, GIF, WebP) and UTF-8 text, told apart by their
  leading bytes. In `texts` and `batch` each prompt is a string or a
  `Prompt`, `{ prompt, files? }`, so each prompt sends its own files:
  `texts(model, pdfs.map((path) => ({ prompt: "Summarize.", files: [path] })))`.
  Each file is gated and read as `fs.read` reads it, once however many prompts
  send it, and one prompt sends at most 14.25 MB of files, which still fits
  Amazon Bedrock's 20 MB request limit once base64-encoded. Any other or
  empty file throws a `TypeError`.
- A batch takes up to 128 prompts, each up to 256 KB. A call's tokens are
  reserved against the run's and the server's budgets before it is sent.

## Embeddings

`submilli:embedding` turns texts into vectors through the aliases the
Blueprint declares ([Blueprint file](/docs/reference/blueprint-file#embedding)):

| Form | Returns |
| --- | --- |
| `embed(model, texts, purpose)` | One `Embeddings`: `vector(i)` is the vector of `texts[i]` |
| `models()` | The `EmbeddingModel`s this caller may use |

- `purpose` is `"query"` for text you search with and `"document"` for text
  you search over. A provider or model with no notion of purpose ignores it:
  OpenAI always, and Hugging Face unless the alias sets
  `query_prompt_name` or `document_prompt_name`. Elsewhere it is sent as
  Voyage `input_type`; Jina `task` (`retrieval.query`, `retrieval.passage`);
  Google `taskType`, or for `gemini-embedding-2` a text prefix the model reads.
- A call returns every vector or throws; nothing is truncated, and there are
  no per-text outcomes. An empty `texts`, more than 128 texts, more than
  2 MiB of text, or a text longer than the alias's `maxInputBytes` throws a
  `RangeError` before anything is sent.
- Every vector has unit length. `vector(i)` returns a `number[]` and `bytes(i)`
  returns `dimensions * 4` bytes of little-endian 32-bit floats; an `i` that
  isn't an integer below `count` throws a `RangeError`.
- The vectors live in the runtime at 4 bytes per number and count against
  `max_execution_memory` until the program drops the result.
- `identity` is opaque: compare the whole string, and don't mix vectors whose
  identities differ. It covers the Blueprint's configuration of the alias and
  can't see a vendor changing a model behind an unchanged name (a risk for
  OpenAI and shared Hugging Face hosting), or a model redeployed at the same
  dedicated Hugging Face endpoint unless the alias's `model` changes. A
  `"query"` and a `"document"` result from one alias share an identity.
  A different `base_url` doesn't change it, except a dedicated Hugging Face
  endpoint's host.
- Failures: `QuotaExceededError` for a budget or the request limit,
  `TypeError` for an unusable provider response, and an `Error` with a reason
  of `rate-limited`, `request-rejected`, `provider-unavailable`, `transport`,
  `timeout`, or `blocked-by-network-policy` for other provider failures. No
  error quotes a text or a vector.

## Modules for Packages and tests

`secrets.get(name)` returns a declared secret's value to a Package. From the
program itself, `main`, it always throws, so a secret's value never reaches
generated code.

`check(capability, context)` from `submilli:security` asks the Blueprint
whether the Package's caller may perform `capability` with the fields in
`context`, and throws `PermissionDeniedError` if not
([Export a function](/docs/packages/export-a-function)).

`label(description)` from `submilli:test` starts a named test, and
`expectException(fn, errorType?)` checks that `fn` throws
([Write tests](/docs/packages/write-tests)).

## Package configuration

`submilli:variables.get(name: string): string | undefined` reads the session's
resolved configuration under the `variables.get { name }` capability.

Every read checks the Package's permission before looking up a value. An
allowed missing name returns `undefined`; a denied name throws
`PermissionDeniedError` whether it exists or not. Main-module reads are always
denied, even under `default: allow`. There is no enumeration or write API.

A browser Package can use this fragment internally:

```typescript
import * as variables from "submilli:variables";

const storeName = variables.get("BROWSER_STORE_NAME");
if (storeName === undefined) {
  throw new Error("BROWSER_STORE_NAME is not configured");
}
```

Grant the Package `variables.get` with `name == "BROWSER_STORE_NAME"`.
[Variable declarations](/docs/reference/blueprint-file#variables) can alias this
name to the session's `USER_ID`. The grant is checked against
`BROWSER_STORE_NAME`; it does not grant access to `USER_ID`. A configured store
name grants no access to that store: the browser service must authenticate the
caller and authorize the resource independently.

Variables hold non-secret configuration and remain fixed for the session.
Use secrets for credentials and `submilli:session` for mutable key-value state.

## Package cost

`submilli:cost.report(entry)` adds what one of the Package's own calls cost to
the [run cost](/docs/reference/http-api#run-cost), under the `cost.report`
capability. `entry.usd` is the amount in US dollars, `entry.usage` the counts
behind it keyed by unit, and `entry.label` what was called, such as a model id.
Give `usd`, `usage`, or both; a report without `usd` is listed unpriced.

```typescript
import { report } from "submilli:cost";

report({ usd: inputTokens * 0.042 / 1000000, usage: { input_tokens: inputTokens }, label: model });
```

The run cost names the reporting Package itself, so a Package cannot report
under another name. Reports from `main` are always refused, even under
`default: allow`. A report is not recorded for replay: a resumed durable run
reports again as it re-runs.

## Durable package finalizers

Packages can register cleanup for remote resources owned by a runtime session:

```typescript
import * as session from "submilli:session";
import * as http from "submilli:http";

export interface ResourceHandle { id: string; url: string; }

export function retain(handle: ResourceHandle): void {
    session.registerFinalizer(handle.id, handle);
}

export function finalizer(key: string, value: ResourceHandle): void {
    const response = http.delete(value.url);
    if (response.status !== 204 && response.status !== 404) {
        throw new Error("Resource cleanup failed");
    }
}
```

The package root exports one fixed, nongeneric
`finalizer(key: string, value: T): void`. Registration arguments must match
`T` and satisfy the same serialization rules as session KV values. Cleanup
checks the stored value against `T` as `value as T` does, so `T` must be a type
`as` accepts.

| Function | Behavior |
| --- | --- |
| `registerFinalizer(key: string, value: unknown): void` | Durably register this package's cleanup arguments and package versions. |
| `unregisterFinalizer(key: string): void` | Remove this package's registration after explicit remote release; absent keys are harmless. |

Both operations require the package-only `session.finalize { key }` capability.
The engine namespaces keys by session and package identity. Packages supply only
the local key; the finalizer receives that original key. Identical keys in
different packages do not conflict. Duplicate live keys within one package/session
are rejected, including across package versions.

Recorded test runs, including their live-call modes, refuse registration with a
catchable error because replay cannot durably own resources. Package code must
compensate for that refusal through its normal immediate-cleanup path. Replay
unregistration validates the local key and treats it as absent.

A successful registration survives separate executions and server restart.
Explicit close, idle expiry, and administrative termination wait for cleanup
attempts. Registration concurrent with termination either commits before closure
or fails; closure stops new resource work and drains existing executions before
finalization. Each attempt has independent fuel/memory limits and a finite timeout
(the configured execution timeout, or 30 seconds when normal runs have none).

Throws, traps, denied permissions, and exhausted budgets record terminal failure
without automatic retry. Other registrations still run. Recovery attempts pending
or interrupted work, so a crash after a remote effect but before its outcome commits
can repeat that effect. Finalizers must be idempotent.

Cleanup uses current blueprint permissions and credentials and loads code from
the installed package store. Registration records the package and dependency
versions, without retaining their code. If a version changes or a package is
unavailable, cleanup fails terminally; upgrades may therefore lose cleanup.
Argument data is released when its registration finishes.

Registration storage has its own quota using the configured session KV limits:
key/value limits, registration count, and total bytes including package-version
metadata. KV writes, replacement,
and deletion do not run finalizers. Finalizers cannot register/unregister finalizers.

Remote creation and registration are separate effects. On a catchable registration
refusal, the package should attempt immediate cleanup. A crash or uncertain storage
failure before acknowledgment still requires a remote lease/idle timeout or other
recovery mechanism; a stored handle does not checkpoint remote process memory.

`GET /v1/sessions/{id}/finalizers` reports package, local key, status, and sanitized
failure category, without arguments or credentials.

Call `registerFinalizer` directly (namespace and named imports are supported)
so the compiler can validate its value against the package finalizer signature.
The REST session-close response includes sanitized finalizer outcomes when
registrations exist; sessions without registrations retain the empty 204 response.
Embedders can use `end_session_with_finalizers` for the same report; the existing
`end_session` boolean API remains available.


<!-- generated:stdlib -->

## `submilli:code`

Workspace tools: numbered reads, search, glob, tree, anchored edits and unified diffs.

| Function | Capability | Description |
| --- | --- | --- |
| `applyPatch(path: string, patch: string): { changed: boolean; diagnostics: { hunk: number; line: number; message: string }[]; diff: string; success: boolean }` |  | Apply a single-file unified patch by unique context, ignoring header positions. |
| `diffFiles(a: string, b: string): string` |  | Unified diff of two strict UTF-8 workspace files. |
| `diffText(a: string, b: string): string` |  | Pure UTF-16 text comparison; unified diff with three context lines. |
| `edit(path: string, oldString: string, newString: string, replaceAll?: boolean, nearLine?: number): { changed: boolean; diagnostics: { hunk: number; line: number; message: string }[]; diff: string; success: boolean }` |  | Replace a unique exact anchor; replaceAll selects every occurrence. |
| `glob(pattern: string): { entries: { depth: number; kind: string; modifiedAt: number; path: string }[]; truncated: boolean }` |  | Match file paths relative to /; newest modification first, path breaks ties. |
| `insertAt(path: string, line: number, text: string): { changed: boolean; diagnostics: { hunk: number; line: number; message: string }[]; diff: string; success: boolean }` |  | Insert text literally before a one-based line; one past the last line appends. |
| `read(path: string, offset?: number, limit?: number): { lines: { line: number; text: string }[]; path: string; truncated: boolean }` |  | Numbered UTF-8 lines; one-based offset, default 200 lines. |
| `search(pattern: string, options?: { caseSensitive?: boolean; context?: number; exclude?: readonly string[]; include?: readonly string[]; limit?: number; mode?: string; path?: string }): { counts: { count: number; path: string }[]; files: string[]; matches: { after: { line: number; text: string }[]; before: { line: number; text: string }[]; line: number; path: string; text: string }[]; truncated: boolean }` |  | Regex search, ignoring hidden and ignored paths. |
| `tree(path: string, depth?: number): { entries: { depth: number; kind: string; modifiedAt: number; path: string }[]; truncated: boolean }` |  | Ignored/hidden paths omitted; symlinks listed but never traversed. |

## `submilli:cost`

Packages report what their calls cost, so the run's cost includes it.

| Function | Capability | Description |
| --- | --- | --- |
| `report(entry: { label?: string; usage?: { [key: string]: number }; usd?: number }): void` | `cost.report` | Report what one of this package's calls cost, so the run's cost includes it. |

## `submilli:crypto`

Hashing, HMAC, and random bytes.

| Function | Capability | Description |
| --- | --- | --- |
| `hmacSha256(key: Uint8Array, message: string \| Uint8Array): Uint8Array` |  | HMAC-SHA-256 of `message` under `key`. |
| `randomBytes(length: number): Uint8Array` |  | Cryptographically secure random bytes from the OS entropy source. |
| `sha256(input: string \| Uint8Array): Uint8Array` |  | SHA-256 digest of `input`. |
| `sha512(input: string \| Uint8Array): Uint8Array` |  | SHA-512 digest of `input`. |
| `timingSafeEqual(a: Uint8Array, b: Uint8Array): boolean` |  | Constant-time byte-array equality, suitable for comparing HMAC tags. |

## `submilli:csv`

RFC 4180 CSV parsing, file reading, and serialization.

| Function | Capability | Description |
| --- | --- | --- |
| `parseRecords(text: string, options?: RecordOptions): { [key: string]: string }[]` |  | Parse RFC 4180 CSV `text` using the first row after `skipRows` as column headers and return each following row as a `Record<string, string>`. |
| `parseRows(text: string, options?: ParseOptions): string[][]` |  | Parse RFC 4180 CSV `text` into an array of string rows (`string[][]`). |
| `readRecords(path: string, options?: RecordOptions): { [key: string]: string }[]` | `fs.read { path }` | Stream and parse an RFC 4180 CSV file under the VFS root using the first row after `skipRows` as headers, returning `Record<string, string>[]`. |
| `readRows(path: string, options?: ParseOptions): string[][]` | `fs.read { path }` | Stream and parse an RFC 4180 CSV file under the VFS root into `string[][]`. |
| `stringify(rows: readonly (readonly string[])[], options?: StringifyOptions): string` |  | Serialize `rows` (`string[][]`) to RFC 4180 CSV text. |

### `ParseOptions`

Options for `parseRows` and `readRows`.

| Member | Description |
| --- | --- |
| `delimiter?: string` | Single ASCII delimiter byte. |
| `limit?: number` | Maximum number of rows to return. |
| `offset?: number` | Parsed data rows to skip before returning results. |
| `skipRows?: number` | Physical lines to skip after UTF-8 BOM stripping and before CSV parsing. |

### `RecordOptions`

Options for `parseRecords` and `readRecords`.

| Member | Description |
| --- | --- |
| `columns?: readonly string[]` | Project only the named columns during parsing. |
| `delimiter?: string` | Single ASCII delimiter byte. |
| `limit?: number` | Maximum number of records to return. |
| `offset?: number` | Data rows (after the header row) to skip before returning results. |
| `skipRows?: number` | Physical lines to skip after UTF-8 BOM stripping and before reading the header row. |

### `StringifyOptions`

Options for `stringify`.

| Member | Description |
| --- | --- |
| `delimiter?: string` | Single ASCII delimiter byte. |
| `lineEnding?: "\n" \| "\r\n"` | Record terminator to emit: `"\n"` (default) or `"\r\n"`. |

## `submilli:embedding`

Remote text embeddings: embed batches into sealed vectors, and models() to discover aliases.

| Function | Capability | Description |
| --- | --- | --- |
| `embed(model: string, texts: readonly string[], purpose: "document" \| "query"): Embeddings` | `embedding.embed { model, input_count: $texts.length }` | Embed `texts` with the alias `model` and return one sealed `Embeddings`: `result.vector(i)` is the vector of `texts[i]`, in input order. |
| `models(): EmbeddingModel[]` | `embedding.embed { model, input_count: 0 }` | The embedding aliases this runtime serves and this caller may use. |

### `EmbeddingModel`

One alias this caller may embed with.

| Member | Description |
| --- | --- |
| `readonly description: string \| undefined` | Operator-authored deployment intent, or `undefined` when none was declared. |
| `readonly dimensions: number` | The length of every vector this alias returns. |
| `readonly identity: string` | The embedding-space identity results from this alias carry. |
| `readonly maxInputBytes: number` | The UTF-8 byte length above which one text is refused before sending. |
| `readonly maxInputTokens: number \| undefined` | The alias's input limit in tokens, or `undefined` when none is known. |
| `readonly name: string` | The alias name, exactly as `embed` expects it. |

### `Embeddings`

The sealed result of `embed`: vectors held by the runtime at 4 bytes per number, in input order, labeled with the embedding-space `identity`.

| Member | Description |
| --- | --- |
| `readonly count: number` | The number of vectors, equal to the number of texts embedded. |
| `readonly dimensions: number` | The length of every vector. |
| `readonly identity: string` | The embedding-space identity of every vector here. |
| `readonly inputTokens: number \| undefined` | Input tokens the provider reported for the whole call, or `undefined` when it reported none. |
| `readonly model: string` | The alias these vectors were embedded with. |
| `bytes(index: number): Uint8Array` | The vector of `texts[index]` as little-endian 32-bit floats: `dimensions * 4` bytes, the compact form for storing a vector. |
| `vector(index: number): number[]` | The vector of `texts[index]` as a `number[]` of `dimensions` numbers. |

## `submilli:fs`

Sandbox filesystem: files and directories under the VFS root.

| Function | Capability | Description |
| --- | --- | --- |
| `append(path: string, content: Uint8Array): void` | `fs.write { path, length: number }` | Append `content` to `path`. |
| `appendText(path: string, content: string): void` | `fs.write { path, length: number }` | UTF-8 append. |
| `bytes(path: string, chunkSize: number): Iterator<Uint8Array>` | `fs.read { path, chunkSize }` | Stream the file at `path` as a constant-memory byte iterator. |
| `copy(from: string, to: string, recursive: boolean): void` | `fs.copy { from, to, recursive }` | Copy `from` to `to`. |
| `cwd(): string` |  | The absolute guest working directory used by relative paths. |
| `exists(path: string): boolean` | `fs.stat { path }` | Returns `true` iff `path` resolves to a filesystem entry under the VFS root. |
| `info(): Info` |  | The active VFS configuration: the root's `mode` (`"none"` / `"ephemeral"` / `"per_session"` / `"named"`), `access`, `volume` and `sizeLimit` (the cap on the bytes its files may hold, or `-1` when none applies), plus `mounts`, the named volumes grafted below the root. |
| `isEmpty(path: string): boolean` | `fs.list { path, recursive: boolean }` | Returns `true` when the directory at `path` has no entries, or the file at `path` has zero bytes. |
| `lines(path: string): Iterator<string>` | `fs.read { path }` | Stream the file at `path` as a constant-memory line iterator. |
| `list(path: string, options?: RecursiveOptions): Iterator<DirEntry>` | `fs.list { path, recursive: boolean }` | List the children of the directory at `path` as a constant-memory iterator of `DirEntry`. |
| `maxReadSize(): number` |  | Maximum number of bytes `read` / `readText` will load whole; past this they throw. |
| `mkdir(path: string, options?: RecursiveOptions): void` | `fs.mkdir { path, recursive: boolean }` | Create the directory at `path`. |
| `move(from: string, to: string): void` | `fs.move { from, to }` | Move / rename. |
| `peek(path: string): Peek` | `fs.stat { path }` | Quick file-only inspection: preview (first ~256 bytes decoded UTF-8 lossy), detected `encoding` (`utf-8` / `utf-16le` / `utf-16be` / `latin1`), `lineEnding` (`lf` / `crlf`), and total `size`. |
| `read(path: string): Uint8Array` | `fs.read { path }` | Read the whole file as a `Uint8Array`. |
| `readBytes(path: string, offset: number, length: number): Uint8Array` | `fs.read { path, length }` | Random-access byte-range read. |
| `readText(path: string): string` | `fs.read { path }` | Read the whole file as a UTF-8 string. |
| `remove(path: string, options?: RecursiveOptions): void` | `fs.remove { path, recursive: boolean }` | Remove the entry at `path`. |
| `size(path: string): number` | `fs.stat { path }` | File size in bytes. |
| `stat(path: string): Stat` | `fs.stat { path }` | Metadata about an entry under the VFS root. |
| `summary(path: string): string` | `fs.list { path, recursive: boolean }` | Describe `path` in a few lines of text, for a program that needs to see what is there before deciding what to read. |
| `write(path: string, content: Uint8Array): void` | `fs.write { path, length: number }` | Write `content` to `path` atomically (temp-file + rename). |
| `writeText(path: string, content: string): void` | `fs.write { path, length: number }` | UTF-8 atomic write. |
| `writer(path: string): FileWriter` | `fs.write { path }` | Open `path` as an append-only `FileWriter`. |

### `DirEntry`

Directory entry yielded by `list(path, options)`.

| Member | Description |
| --- | --- |
| `readonly kind: string` | `"file"` / `"directory"` / `"symlink"` / `"other"`. |
| `readonly name: string` | Basename of the entry (no parent path). |
| `readonly path: string` | Full guest-visible path under the VFS root, with a leading `/`. |
| `readonly size: number` | File size in bytes; `0` for non-files. |

### `FileWriter`

Append-only writer returned by `writer(path)`.

| Member | Description |
| --- | --- |
| `close(): void` | Flush the internal buffer, fsync the temp file, and atomically rename it over the destination. |
| `writeBytes(bytes: Uint8Array): void` | Append `bytes` to the buffer. |
| `writeLine(line: string): void` | Append `line` followed by `\n` (LF). |

### `Info`

VFS configuration returned by `info()`: the root's `mode`, `access`, `volume` and `sizeLimit` (`-1` when no limit applies), plus its `mounts`.

| Member | Description |
| --- | --- |
| `readonly access: string` | `"read_write"`, or `"read_only"` when every write to the root throws a `PermissionDeniedError`. |
| `readonly mode: string` | The root's mode: `"none"` / `"ephemeral"` / `"per_session"` / `"named"`. |
| `readonly mounts: MountInfo[]` | The named volumes mounted below the root, sorted by path; empty when there are none. |
| `readonly sizeLimit: number` | The most bytes the files in the root may hold, or `-1` when no limit applies. |
| `readonly volume: string` | The named volume backing the root under `mode: "named"`; `""` otherwise, and for a directory `submilli run --vfs` exposes. |

### `MountInfo`

One volume mounted below the VFS root, as `info().mounts` lists it.

| Member | Description |
| --- | --- |
| `readonly access: string` | `"read_write"`, or `"read_only"` when every write under `path` throws a `PermissionDeniedError`. |
| `readonly mode: string` | Always `"named"`: mounts are named volumes the server declares. |
| `readonly path: string` | The guest path the volume is mounted at, such as `/memory`. |
| `readonly sizeLimit: number` | The most bytes the volume may hold, shared with everyone who mounts it, or `-1` when no limit applies. |
| `readonly volume: string` | The volume's name. |

### `Peek`

Lightweight file-only inspection — preview + transport metadata.

| Member | Description |
| --- | --- |
| `readonly encoding: string` | Detected text encoding: `"utf-8"` / `"utf-16le"` / `"utf-16be"` / `"latin1"`. |
| `readonly lineEnding: string` | `"crlf"` if a CRLF sequence appears in the preview; `"lf"` otherwise (including files with no line terminators yet). |
| `readonly preview: string` | First ~256 bytes of the file decoded as UTF-8 lossy. |
| `readonly size: number` | Total file size in bytes — same value as `size(path)`. |

### `RecursiveOptions`

Options for mkdir, remove and list.

| Member | Description |
| --- | --- |
| `recursive?: boolean` | Include descendants or create missing parents. |

### `Stat`

Filesystem metadata returned by `stat(path)`.

| Member | Description |
| --- | --- |
| `readonly kind: string` | One of `"file"` / `"directory"` / `"symlink"` / `"other"`. |
| `readonly modifiedAt: number` | Last-modified timestamp in milliseconds since the Unix epoch. |
| `readonly size: number` | File size in bytes. |

## `submilli:git`

Capability-controlled Git repositories in the VFS, with HTTPS remotes.

### `Repository`

A repository under the VFS root.

| Member | Capability | Description |
| --- | --- | --- |
| `static clone(url: string, path: string, options?: { branch?: string; depth?: number; full?: boolean; singleBranch?: boolean }): Repository` | `git.clone { path, remote: $url, remoteName: "origin", branch: string }` | Shallow single-branch clone of an HTTPS repository (default depth 50, singleBranch true) into an empty VFS directory, following remote HEAD unless branch is specified. |
| `static init(path: string, options?: { branch?: string }): Repository` | `git.init { path }` | Initialize a repository, default branch main. |
| `static open(path: string): Repository` | `git.open { path }` | Open an ordinary repository under the VFS root. |
| `constructor(path: string)` |  |  |
| `add(paths: readonly string[]): void` | `git.write { path: string }` | Stage explicit files or directories, including deletions. |
| `addRemote(name: string, url: string): void` | `git.write { path: string }` | Add a named HTTPS remote, for example origin or upstream. |
| `branches(): { current: boolean; id: string; name: string }[]` | `git.read { path: string }` | List local branches. |
| `commit(message: string, options?: { allowEmpty?: boolean }): string` | `git.commit { path: string, branch: string }` | Commit staged changes with Blueprint identity and return the commit ID. |
| `createBranch(name: string, start?: string): void` | `git.write { path: string }` | Create a branch without overwriting an existing branch. |
| `diff(options?: { from?: string; mode?: string; to?: string }): { binaryPaths: string[]; patch: string }` | `git.read { path: string }` | Compare working (default), staged, or refs (requires from and to). |
| `fetch(remote?: string, branch?: string, options?: { depth?: number; full?: boolean }): { branches: string[] }` | `git.fetch { path: string, remoteName: $remote, remote: string, branch: string }` | Fetch remote-tracking branches, defaulting to shallow depth 50 in an empty repository and preserving existing shallow or full history otherwise; pass { depth } or { full: false } for a shallow fetch, or { full: true } for full history / unshallowing. |
| `log(options?: { limit?: number; offset?: number; path?: string; ref?: string }): { commits: { authorEmail: string; authorName: string; id: string; message: string }[]; nextOffset?: number }` | `git.read { path: string }` | Read history, default 50 commits from HEAD; limit 1..1000, nonnegative integer offset; path keeps commits that changed that file and ref starts at that commit. |
| `ls(ref: string, path?: string): { kind: string; path: string }[]` | `git.read { path: string }` | List files and directories in a repository-relative directory at a commit. |
| `pull(remote?: string, branch?: string, options?: { depth?: number; full?: boolean }): { current: string; previous: string }` | `git.fetch { path: string, remoteName: $remote, remote: string, branch: string }` | Fetch and fast-forward the current branch under git.fetch, preserving existing shallow or full history by default; pass { depth } or { full: false } for a shallow fetch, or { full: true } for full history / unshallowing. |
| `push(remote?: string, branch?: string): { branch: string; current: string; previous?: string; upToDate: boolean }` | `git.push { path: string, remoteName: $remote, remote: string, branch: string }` | Push a local branch to an HTTPS remote under git.push. |
| `remotes(): { name: string; url: string }[]` | `git.read { path: string }` | List named remotes without credentials. |
| `setRemoteUrl(name: string, url: string): void` | `git.write { path: string }` | Update an existing remote's HTTPS URL. |
| `show(ref: string, path: string): Uint8Array` | `git.read { path: string }` | Read file bytes from a commit. |
| `status(): { branch?: string; clean: boolean; entries: { path: string; staged: string; unstaged: string; untracked: boolean }[] }` | `git.read { path: string }` | Inspect staged, unstaged and untracked paths. |
| `switchBranch(name: string): void` | `git.write { path: string }` | Switch local branches; requires a completely clean working tree. |

## `submilli:http`

Outbound HTTP requests, and downloads into the filesystem.

| Function | Capability | Description |
| --- | --- | --- |
| `delete(url: string, headers?: Headers): Response` | `http.delete { host: $url.host, path: $url.path, body_size: number, timeout_ms: number }` | Issue a synchronous HTTP DELETE. |
| `download(url: string, path: string, options?: DownloadOptions): DownloadResult` | `http.download { host: $url.host, url_path: $url.path, vfs_path: $path, max_bytes: number, overwrite: boolean, decompress: boolean }`<br>`fs.write { path, max_bytes: number }` | Download a remote file directly to the VFS — wget-style. |
| `get(url: string, headers?: Headers): Response` | `http.get { host: $url.host, path: $url.path, body_size: number, timeout_ms: number }` | Issue a synchronous HTTP GET. |
| `head(url: string, headers?: Headers): Response` | `http.head { host: $url.host, path: $url.path, body_size: number, timeout_ms: number }` | Issue a synchronous HTTP HEAD. |
| `options(url: string, headers?: Headers): Response` | `http.options { host: $url.host, path: $url.path, body_size: number, timeout_ms: number }` | Issue a synchronous HTTP OPTIONS. |
| `patch(url: string, body?: string \| Uint8Array \| { [key: string]: unknown } \| readonly unknown[] \| null, headers?: Headers): Response` | `http.patch { host: $url.host, path: $url.path, body_size: number, timeout_ms: number }` | Issue a synchronous HTTP PATCH. |
| `post(url: string, body?: string \| Uint8Array \| { [key: string]: unknown } \| readonly unknown[] \| null, headers?: Headers): Response` | `http.post { host: $url.host, path: $url.path, body_size: number, timeout_ms: number }` | Issue a synchronous HTTP POST. |
| `put(url: string, body?: string \| Uint8Array \| { [key: string]: unknown } \| readonly unknown[] \| null, headers?: Headers): Response` | `http.put { host: $url.host, path: $url.path, body_size: number, timeout_ms: number }` | Issue a synchronous HTTP PUT. |
| `request(method: string, url: string, body?: string \| Uint8Array \| { [key: string]: unknown } \| readonly unknown[] \| null, headers?: Headers): Response` | `http.request { method, host: $url.host, path: $url.path, body_size: number, timeout_ms: number }` | Issue an HTTP request with a runtime-chosen verb. |

### `DownloadOptions`

Options bag for [`download`].

| Member | Description |
| --- | --- |
| `decompress?: boolean` | When `true`, transparently gunzip / unzstd the response if the `Content-Encoding` header (or URL suffix `.gz` / `.zst`) advertises a compressed stream. |
| `headers?: Headers \| undefined` | Request headers — typically used for auth (`Authorization: Bearer …`). |
| `maxBytes?: number` | Maximum bytes to write to disk (post-decompression when `decompress` is true). |
| `overwrite?: boolean` | When `true`, clobber an existing file at `path`. |
| `timeout?: number` | Per-request timeout in milliseconds. |

### `DownloadResult`

Result of [`download`] — what was written, where, and the response metadata.

| Member | Description |
| --- | --- |
| `readonly bytesWritten: number` | Bytes actually written to disk (post-decompression when `decompress` was set). |
| `readonly contentType: string` | `Content-Type` header from the response, lowercased. |
| `readonly duration_ms: number` | Wall-clock duration of the download in milliseconds, measured from temp-file open through atomic rename. |
| `readonly finalUrl: string` | Final URL after any redirects. |
| `readonly path: string` | The VFS path the file was written to — echoes the `path` argument. |
| `readonly status: number` | HTTP status code (e.g. `200`). |

### `Headers`

HTTP header bag: `Map<string, string>` with names lowercased on the wire.

```typescript
type Headers = Map<string, string>;
```

### `Response`

Result of an HTTP call — status, headers, body, and the final URL after any redirects.

| Member | Description |
| --- | --- |
| `readonly body: string` | Response body, decoded as UTF-8. |
| `readonly headers: Headers` | Response headers. |
| `readonly ok: boolean` | `true` iff `status` is in the 2xx range. |
| `readonly status: number` | HTTP status code (e.g. `200`, `404`). |
| `readonly statusText: string` | Reason phrase (e.g. `"OK"`, `"Not Found"`). |
| `readonly url: string` | Final URL after any redirects. |
| `json<T>(): T` | Parse the response body as JSON and decode it as `T`, for example `r.json<User>()`. |
| `throwForStatus(): void` | Throw if `ok` is `false`. |
| `toString(): string` | Concise description of the response — `"Response(200 OK, https://...)"`. |

## `submilli:human`

Ask a person one or more questions, answered with text or choices, and wait durably for the answers.

| Function | Capability | Description |
| --- | --- | --- |
| `ask(question: Question, options?: AskOptions): Answer` | `human.ask { to: $options.to, answer: $question.answer, sensitive: $question.sensitive, count: number }` | Ask a person one `question` or an array of 1 to 10 `questions` and wait for the answers: text, or what they picked from `choices`. |
| `ask(questions: readonly Question[], options?: AskOptions): Answers` | `human.ask { to: $options.to, answer: $question.answer, sensitive: $question.sensitive, count: number }` | Ask a person one `question` or an array of 1 to 10 `questions` and wait for the answers: text, or what they picked from `choices`. |

### `Answer`

What single-question `ask` returns: a `TextAnswer` or a `ChoiceAnswer`, told apart by `answer`.

```typescript
type Answer = ChoiceAnswer | TextAnswer;
```

### `AnswerValue`

One answer in `Answers.answers`: a `TextAnswerValue` or a `ChoiceAnswerValue`, told apart by `answer`.

```typescript
type AnswerValue = ChoiceAnswerValue | TextAnswerValue;
```

### `Answers`

What multi-question `ask` returns: `answers` in question order, plus who answered and when.

| Member | Description |
| --- | --- |
| `readonly answeredAt: string` | When they answered: an ISO 8601 instant in UTC. |
| `readonly answeredBy: string` | Who answered, as the host names them, such as `"user:dana"`. |
| `readonly answers: AnswerValue[]` | One answer per question, in the same order as `questions`. |

### `AskOptions`

Whom `ask` asks, how long it waits, and when a cleared blocker may auto-dismiss it.

| Member | Description |
| --- | --- |
| `readonly dismissWhen?: DismissCondition` | Optional host-evaluated condition that auto-dismisses the question with `NoAnswerError` (`reason = "dismissed"`) if the blocker clears while unanswered and no human has taken control. |
| `readonly timeout?: string` | How long to wait, such as `"90s"`, `"10m"` or `"2h"`, capped by the host's approval timeout, which is also the default. |
| `readonly to?: "admin" \| "human"` | Whom to ask: the person the run acts for (`"human"`, the default) or an administrator (`"admin"`). |

### `Choice`

One option of a choice question.

| Member | Description |
| --- | --- |
| `readonly description?: string` | A line under the label, saying what the choice means. |
| `readonly label?: string` | What the person sees; `value` when absent. |
| `readonly value: string` | What `selected` holds when this choice is picked. |

### `ChoiceAnswer`

The answer to a `ChoiceQuestion`.

| Member | Description |
| --- | --- |
| `readonly answer: "choice"` | Answered by picking. |
| `readonly answeredAt: string` | When they answered: an ISO 8601 instant in UTC. |
| `readonly answeredBy: string` | Who answered, as the host names them, such as `"user:dana"`. |
| `readonly other?: string` | The person's own answer, when the question allowed `other` and they wrote one, beside or instead of a pick. |
| `readonly selected: string[]` | The `value` of each choice picked, at most one unless the question allowed `multiple`, and none only when the person wrote `other` instead. |

### `ChoiceAnswerValue`

The answer value for one `ChoiceQuestion` in a multi-question `ask`.

| Member | Description |
| --- | --- |
| `readonly answer: "choice"` | Answered by picking. |
| `readonly other?: string` | The person's own answer, when the question allowed `other` and they wrote one, beside or instead of a pick. |
| `readonly selected: string[]` | The `value` of each choice picked, at most one unless the question allowed `multiple`, and none only when the person wrote `other` instead. |

### `ChoiceQuestion`

A question answered by picking from choices.

| Member | Description |
| --- | --- |
| `readonly answer: "choice"` | Answered by picking from `choices`. |
| `readonly choices: readonly Choice[]` | What the person may pick: 1 to 20, with unique values. |
| `readonly multiple?: boolean` | Whether the person may pick several, rather than one (the default). |
| `readonly other?: boolean` | The person may also write an answer of their own, in `other`. |
| `readonly text: string` | The question, as the person reads it. |

### `DismissCondition`

Optional declarative condition allowing the host to auto-dismiss an unanswered question when its blocker clears on its own, provided no human has taken interactive control.

| Member | Description |
| --- | --- |
| `readonly kind: string` | Host-supported blocker-cleared condition name (for example, `"browser.page_cleared"`). |
| `readonly params: { [key: string]: DismissParamValue }` | Structured, non-secret predicate parameters validated by the host evaluator (at most 2 KiB as JSON). |
| `readonly settleSeconds?: number` | Whole seconds (0 to 60) the condition must stay cleared before auto-dismissing; defaults to the host's settle window. |

### `DismissParamValue`

Scalar or string-array parameter value inside `DismissCondition.params`.

```typescript
type DismissParamValue = number | string | boolean | readonly string[];
```

### `Question`

What `ask` asks: a `TextQuestion` or a `ChoiceQuestion`, told apart by `answer`.

```typescript
type Question = ChoiceQuestion | TextQuestion;
```

### `TextAnswer`

The answer to a `TextQuestion`.

| Member | Description |
| --- | --- |
| `readonly answer: "text"` | Answered with text. |
| `readonly answeredAt: string` | When they answered: an ISO 8601 instant in UTC. |
| `readonly answeredBy: string` | Who answered, as the host names them, such as `"user:dana"`. |
| `readonly text: string` | What the person wrote. |

### `TextAnswerValue`

The answer value for one `TextQuestion` in a multi-question `ask`.

| Member | Description |
| --- | --- |
| `readonly answer: "text"` | Answered with text. |
| `readonly text: string` | What the person wrote. |

### `TextQuestion`

A question answered with text.

| Member | Description |
| --- | --- |
| `readonly answer: "text"` | Answered with text. |
| `readonly initial?: string` | Text the answer starts from, which the person may edit or send as is; never on a `sensitive` question. |
| `readonly maxLength?: number` | The longest answer, in UTF-16 code units as `string.length` counts them: a whole number from 1 to 65536. |
| `readonly sensitive?: boolean` | The answer is a credential, such as a sign-in code: only a package may ask, and the answer is never logged or shown back. |
| `readonly text: string` | The question, as the person reads it. |

## `submilli:llm`

Gated model calls: text/texts for text, call<T>/batch<T> for checked values, and models() to discover them.

| Function | Capability | Description |
| --- | --- | --- |
| `batch<T>(model: string, prompts: readonly (string \| Prompt)[]): Completion<T>[]` | `llm.call { model, prompt_count: $prompts.length }` | Send every prompt to `model` and return one `Completion` each, positionally: `result[i]` is the outcome of `prompts[i]`, including when that element failed. |
| `call<T>(model: string, prompt: string, files?: readonly string[]): Completion<T>` | `llm.call { model, prompt_count: 1 }` | Send one prompt to `model` and return its answer checked as a `T`: `{ ok: true, value }` or `{ ok: false, reason, message }`. |
| `models(): Model[]` | `llm.call { prompt_count: 0 }` | The models this runtime serves and this caller may call. |
| `text(model: string, prompt: string, files?: readonly string[]): Completion<string>` | `llm.call { model, prompt_count: 1 }` | Send one prompt to `model` and return its completion text as a `Completion<string>`: `{ ok: true, value }` or `{ ok: false, reason, message }`. |
| `texts(model: string, prompts: readonly (string \| Prompt)[]): Completion<string>[]` | `llm.call { model, prompt_count: $prompts.length }` | Send every prompt to `model` and return one `Completion<string>` each, positionally: `result[i]` is the text outcome of `prompts[i]`, including when that element failed. |

### `Completion`

One prompt's outcome: `Success<T>` when the model stopped naturally, `Failure` otherwise.

```typescript
type Completion<T> = Failure | Success<T>;
```

### `Failure`

The `ok: false` arm of a `Completion<T>`: why this element is not a clean completion, and the partial `text` when the model produced some.

| Member | Description |
| --- | --- |
| `readonly finishReason?: string` | The provider's own raw stop reason, for diagnosis only. |
| `readonly inputTokens?: number` | Prompt tokens the provider reported for this element, absent when indeterminate. |
| `readonly message: string` | A fixed classification of the failure, or for `"invalid-output"` the type the response did not match. |
| `readonly ok: false` | `false`: this element is not a clean completion. |
| `readonly outputTokens?: number` | Completion tokens the provider reported for this element, absent when indeterminate. |
| `readonly reason: "cancelled" \| "content-filtered" \| "incomplete" \| "invalid-output" \| "provider-unavailable" \| "rate-limited" \| "request-rejected" \| "transport" \| "truncated"` | Why this element is not a clean completion. |
| `readonly retryable: boolean` | Whether re-sending this identical prompt could plausibly succeed. |
| `readonly status?: number` | The HTTP status the provider answered with, absent when none was observed — which is what distinguishes a dead connection from a provider that answered with an error. |
| `readonly text?: string` | The partial text of a truncated or filtered completion, absent when the model produced none at all. |

### `Model`

One model this caller may call.

| Member | Description |
| --- | --- |
| `readonly contextWindow?: number` | The model's context window in tokens, absent when the operator declared none. |
| `readonly description?: string` | Operator-authored deployment intent, absent when none was declared. |
| `readonly name: string` | The model name, exactly as `call` and `batch` expect it. |

### `Prompt`

One prompt of `texts` or `batch` with the files sent with it: `{ prompt: "Summarize.", files: ["/attachments/report.pdf"] }`.

| Member | Description |
| --- | --- |
| `readonly files?: readonly string[]` | Paths of files in this program's filesystem, sent to the model with this prompt only, before its text. |
| `readonly prompt: string` | The prompt text. |

### `Success`

The `ok: true` arm of a `Completion<T>`: the model stopped naturally and `value` is its answer — the text, or the checked `T`.

| Member | Description |
| --- | --- |
| `readonly inputTokens?: number` | Prompt tokens the provider reported. |
| `readonly ok: true` | `true`: the model stopped naturally and `value` holds its answer. |
| `readonly outputTokens?: number` | Completion tokens the provider reported, with the same absent-means-indeterminate rule as `inputTokens`. |
| `readonly value: T` | The completion text from `text`/`texts`, or from `call<T>`/`batch<T>` the parsed response, checked against `T` field by field. |

## `submilli:secrets`

Policy-gated access to Blueprint-declared secrets.

| Function | Capability | Description |
| --- | --- | --- |
| `get(secret: string): string \| undefined` | `secrets.get { name: $secret }` | Resolve a Blueprint-declared secret by name. |

## `submilli:session`

Session-scoped key-value state and durable package-owned resource cleanup.

| Function | Capability | Description |
| --- | --- | --- |
| `get<T>(key: string): T \| undefined` | `session.read { key }` | Read a session value, checked against `T`. |
| `has(key: string): boolean` | `session.read { key }` | Whether the session holds an entry for `key`. |
| `list(prefix: string, limit: number, cursor?: string): Page` | `session.list { prefix }`<br>`session.read { key } - per candidate key` | Enumerate session keys starting with `prefix`, in UTF-16 code-unit order. |
| `registerFinalizer(key: string, value: unknown): void` | `session.finalize { key }` | Register durable cleanup using this package's finalizer(key, value). |
| `remove(key: string): boolean` | `session.remove { key }` | Delete `key`. |
| `set(key: string, value: unknown): void` | `session.write { key }` | Store `value` under `key`, replacing any previous entry. |
| `unregisterFinalizer(key: string): void` | `session.finalize { key }` | Forget cleanup after releasing the resource. |

### `Entry`

One key a `list` page discloses.

| Member | Description |
| --- | --- |
| `readonly key: string` | The session key, in the exact code units it was stored under. |
| `readonly sizeBytes: number` | Serialized size of the stored value in bytes — the value alone, not the key and not the store's per-entry overhead. |

### `Page`

One page of a `list` call: the `entries` it discloses and the `nextCursor` that continues it.

| Member | Description |
| --- | --- |
| `readonly entries: Entry[]` | The keys this page discloses, in UTF-16 code-unit order. |
| `readonly nextCursor: string \| undefined` | Opaque cursor for the next page, or `undefined` when no further matching key remains. |

## `submilli:url`

URL parse/build and query-string handling. Pure compute.

| Function | Capability | Description |
| --- | --- | --- |
| `build(protocol: string, host: string, port: number \| undefined, path: string, query: Query, fragment?: string): string` |  | Serialise URL parts to an absolute URL string. |
| `decodeComponent(s: string): string` |  | Percent-decode `s`. |
| `decodeQuery(s: string): Query` |  | Parse a URL-encoded query string into a `Query` (`Map<string, string>`). |
| `encodeComponent(s: string): string` |  | Percent-encode `s` per RFC 3986 (UTF-8 then `%HH` for every byte that isn't an ASCII alphanumeric or one of `-`, `.`, `_`, `~`). |
| `encodeQuery(query: Query): string` |  | Serialise a `Query` (`Map<string, string>`) to a URL-encoded query string (`k=v&k=v`). |
| `parse(url: string): URL` |  | Parse an absolute URL string into its parts. |

### `Query`

Query-string parameter map.

```typescript
type Query = Map<string, string>;
```

### `URL`

Parsed URL parts — the return type of `parse`.

| Member | Description |
| --- | --- |
| `readonly fragment: string \| undefined` | Fragment string (without the `#` prefix), or `undefined` when the URL has no `#` segment. |
| `readonly host: string` | Host name, e.g. `"api.pied-piper.example"`. |
| `readonly path: string` | Path component, including the leading `/`. |
| `readonly port: number \| undefined` | Port number, or `undefined` when the URL omits one. |
| `readonly protocol: string` | Scheme, e.g. `"https"`. |
| `readonly query: Query` | Query parameters as a `Query` (`Map<string, string>`). |

## `submilli:uuid`

UUID v4/v7 generation and validation.

| Function | Capability | Description |
| --- | --- | --- |
| `v4(): string` |  | Generate a random UUID v4 (RFC 4122). |
| `v7(): string` |  | Generate a time-ordered UUID v7 (RFC 9562). |
| `validate(string: string): boolean` |  | Returns `true` if `string` is a valid UUID (any version), `false` otherwise. |

## `submilli:variables`

Immutable Blueprint/session configuration for packages.

| Function | Capability | Description |
| --- | --- | --- |
| `get(name: string): string \| undefined` | `variables.get { name }` | Read immutable Blueprint/session configuration. |

## `submilli:ws`

Single-shot durable WebSocket RPC exchanges.

| Function | Capability | Description |
| --- | --- | --- |
| `exchange(url: string, messages: string \| Uint8Array \| readonly Message[], options?: ExchangeOptions): ExchangeResult` | `ws.exchange { host: $url.host, path: $url.path, protocol: $url.protocol, message_count: number, payload_bytes: number, timeout_ms: number }` | Perform one atomic WebSocket RPC exchange: connect, send `messages` in order, wait for the first (or `matchJson`-matching) reply frame, close cleanly, and return it. |

### `ExchangeOptions`

Options for one atomic WebSocket RPC exchange.

| Member | Description |
| --- | --- |
| `headers?: Headers` | Extra HTTP/1.1 upgrade handshake headers. |
| `matchJson?: { [key: string]: MatchValue }` | Declarative matcher for skipping unsolicited frames (such as CDP or JSON-RPC events). |
| `maxBytes?: number` | Maximum cumulative inbound payload bytes across all frames (including skipped frames). |
| `maxFrames?: number` | Maximum inbound data frames inspected before failing when `matchJson` is set. |
| `subprotocols?: readonly string[]` | WebSocket subprotocols (`Sec-WebSocket-Protocol`), in preference order. |
| `timeoutMs?: number` | End-to-end deadline in milliseconds (DNS + TCP + TLS + handshake + send + recv + close). |

### `ExchangeResult`

Result of one atomic WebSocket RPC exchange.

| Member | Description |
| --- | --- |
| `readonly bytes?: Uint8Array` | Raw payload bytes when `kind === "binary"`. |
| `readonly kind: "binary" \| "text"` | Matched reply frame kind. |
| `readonly skippedFrames: number` | Count of unsolicited inbound data frames skipped before the matched reply arrived. |
| `readonly subprotocol?: string` | Negotiated `Sec-WebSocket-Protocol` value when `options.subprotocols` was supplied and accepted by the peer. |
| `readonly text?: string` | UTF-8 text payload when `kind === "text"`. |

### `Headers`

Handshake header bag (`Map<string, string>`), matching `submilli:http`.

```typescript
type Headers = Map<string, string>;
```

### `MatchValue`

Scalar JSON value accepted by `matchJson` property comparisons.

```typescript
type MatchValue = number | string | boolean | null;
```

### `Message`

A single outbound WebSocket data frame: UTF-8 text or raw binary bytes.

```typescript
type Message = string | Uint8Array;
```

<!-- /generated:stdlib -->
