---
title: "Server settings"
description: "Every submilli-server setting with its config-file key, flag, and SUBMILLI_* variable, the precedence between them, and the tokens, directories, secret store, volumes, outbound network block, limits, telemetry, usage count, health, logs, audit trail, and shutdown they control."
slug: reference/server-settings
sidebar:
  order: 9
authorship:
  label: ai-assisted
  confirmed: true
  contentHash: "7d92b282888ce11d94a187b35776703663b5e1f4fd8465a3ebb1bc23837ba0e3"
  confirmedAt: "2026-10-15T18:11:14.000Z"
---

This page describes how `submilli-server` is configured. It covers every
setting with its config-file key, flag, and environment variable, how the three combine,
and what each group of settings controls.

## Config file

The config file is YAML, named by `--config <path>` or `SUBMILLI_CONFIG`, and
read once at startup. Every key is optional. A key the server doesn't know
stops it from starting, ``unknown field `prot`, expected one of `bind`,
`port`, …``.

## Settings

A top-level key has the flag `--` plus the key with `-` for `_`, and the
variable `SUBMILLI_` plus the key in capitals. Keys inside a block have the
flat names listed. A dash means the form doesn't exist.

| File key | Flag | Variable | Type | Default | Description |
| --- | --- | --- | --- | --- | --- |
| — | `--config` | `SUBMILLI_CONFIG` | path | none | The config file. |
| `bind` | `--bind` | `SUBMILLI_BIND` | IP address | `127.0.0.1` | Address to listen on. See [`bind` and `port`](#bind-and-port). |
| `port` | `--port` | `SUBMILLI_PORT` | port number | `8128` | TCP port to listen on. |
| `tls.cert_file` | `--tls-cert-file` | `SUBMILLI_TLS_CERT_FILE` | path | none | PEM certificate chain. See [TLS](#tls). |
| `tls.key_file` | `--tls-key-file` | `SUBMILLI_TLS_KEY_FILE` | path | none | Matching PEM private key. |
| — | — | `SUBMILLI_SERVER_TOKEN` | string | none | An API token with the `admin` role. See [`api_tokens`](#api_tokens). |
| `api_tokens` | — | — | list | `[]` | API tokens, each read from a file. |
| `allow_unauthenticated` | `--allow-unauthenticated` | `SUBMILLI_ALLOW_UNAUTHENTICATED` | boolean | `false` | Serve without API tokens. |
| `mcp_allowed_hosts` | `--mcp-allowed-host`, repeatable | `SUBMILLI_MCP_ALLOWED_HOSTS`, comma-separated | list of `host[:port]` | `[]` | `Host` headers the MCP endpoint accepts beside the loopback names. See [`mcp_allowed_hosts`](#mcp_allowed_hosts). |
| `mcp_oauth` | — | — | block | no providers | OAuth client registrations for MCP servers. See [`mcp_oauth`](#mcp_oauth). |
| `github_token_file` | — | — | path | none | GitHub token for Package installs. See [`github_token_file`](#github_token_file). |
| `database_path` | `--database-path` | `SUBMILLI_DATABASE_PATH` | path | `$SUBMILLI_HOME/server/db/submilli.db` | SQLite database file. |
| `blueprint_dir` | `--blueprint-dir` | `SUBMILLI_BLUEPRINT_DIR` | path | `$SUBMILLI_HOME/server/blueprints` | Obsolete. |
| `session_store_dir` | `--session-store-dir` | `SUBMILLI_SESSION_STORE_DIR` | path | `$SUBMILLI_HOME/server/sessions` | Session lifecycle records. |
| `package_store_dir` | `--package-store-dir` | `SUBMILLI_PACKAGE_STORE_DIR` | path | `$SUBMILLI_HOME/server/packages` | Installed Packages. |
| `volume_dir` | `--volume-dir` | `SUBMILLI_VOLUME_DIR` | path | `$SUBMILLI_HOME/server/volumes` | `managed-local` volumes, `per_session` files, `ephemeral` scratch, and private durable objects. See [Directories](#directories). |
| — | `--create-volume-dir` | — | boolean | `false` | Create a missing `volume_dir` at startup. See [Directories](#directories). |
| `secret_store.dir` | `--secret-store-dir` | `SUBMILLI_SECRET_STORE_DIR` | path | `$SUBMILLI_HOME/server/secrets` | The encrypted secret store. See [`secret_store`](#secret_store). |
| `secret_store.key_file` | `--secret-store-key-file` | `SUBMILLI_SECRET_STORE_KEY_FILE` | path | none | File holding the store's key. |
| `secret_store.key_env` | `--secret-store-key-env` | `SUBMILLI_SECRET_STORE_KEY_ENV` | variable name | `SUBMILLI_SECRET_KEY` | Variable holding the store's key. |
| `volumes` | — | — | map | `{}` | Named volumes Blueprints may use. See [`volumes`](#volumes). |
| `network.allow_ip` | `--allow-ip`, repeatable | `SUBMILLI_ALLOW_IP`, comma-separated | list of IP addresses or CIDR ranges | `[]` | Addresses the outbound block lets through. See [`network`](#network). |
| `network.allow_localhost` | `--allow-localhost` | `SUBMILLI_ALLOW_LOCALHOST` | boolean | `false` | Let outbound calls reach loopback. |
| `network.allow_private` | `--allow-private` | `SUBMILLI_ALLOW_PRIVATE` | boolean | `false` | Let outbound calls reach the private ranges. |
| `max_execution_memory` | `--max-execution-memory` | `SUBMILLI_MAX_EXECUTION_MEMORY` | megabytes, at least 1 | `50` | Memory one run may hold. See [Limits](#limits). |
| `max_execution_time` | `--max-execution-time` | `SUBMILLI_MAX_EXECUTION_TIME` | seconds | `0`, no limit | Time one run may take. |
| `max_execution_fuel` | `--max-execution-fuel` | `SUBMILLI_MAX_EXECUTION_FUEL` | count, at least 1 | `1T` | Fuel one run may burn. |
| `max_execution_stack` | `--max-execution-stack` | `SUBMILLI_MAX_EXECUTION_STACK` | kibibytes, 1 to 16384 | `512` | Stack one run may use. |
| `http_max_response_size` | `--http-max-response-size` | `SUBMILLI_HTTP_MAX_RESPONSE_SIZE` | megabytes, at least 1 | `50` | Maximum buffered `submilli:http` response body size (every verb except `download`). |
| `http_max_download_size` | `--http-max-download-size` | `SUBMILLI_HTTP_MAX_DOWNLOAD_SIZE` | megabytes, at least 1 | `500` | Default and maximum streaming `submilli:http.download` size into the VFS (also the default `max_bytes` context checked by Blueprint rules when `maxBytes` is omitted). |
| `max_llm_tokens` | `--max-llm-tokens` | `SUBMILLI_MAX_LLM_TOKENS` | count, at least 1 | `20M` | Model tokens across all runs. |
| `max_execution_llm_tokens` | `--max-execution-llm-tokens` | `SUBMILLI_MAX_EXECUTION_LLM_TOKENS` | count, at least 1 | `1M` | Model tokens one run may spend. |
| `max_llm_concurrency` | `--max-llm-concurrency` | `SUBMILLI_MAX_LLM_CONCURRENCY` | prompts, at least 1 | `4` | Prompts of one `llm.batch` in flight at once. |
| `durable_objects.inline_threshold` | — | — | bytes or size string | `64KiB` | Maximum serialized effect-history entry size kept inline. Equality stays inline. Accepts `0` through 64 MiB + 64 KiB. No separate directory or capacity setting. See [effect-history storage](/docs/reference/run-recovery#effect-history-storage). |
| `durable_execution` | — | — | boolean | `false` | Retain and recover persistent session executions. Requires persistent SQLite and an encryption key. See [run recovery](/docs/reference/run-recovery). |
| `max_durable_runs` | — | — | runs | `4` | Maximum simultaneous durable session runs. Must be positive. |
| `max_suspended_runs` | `--max-suspended-runs` | `SUBMILLI_MAX_SUSPENDED_RUNS` | runs | `256` | Runs waiting at once, across the server, on the harness at an [application tool](/docs/reference/http-api#application-tools) call or on an [approval](/docs/reference/http-api#approvals). Each holds its program in memory. `0` turns application tool calls and approvals off. |
| `max_last_run_size` | `--max-last-run-size` | `SUBMILLI_MAX_LAST_RUN_SIZE` | megabytes | `64` | The largest [last run](/docs/reference/http-api#get-v1sessionssession_idlast-run) a session keeps, as JSON. A larger one keeps only its size, and its last-run answers `413`. |
| `idempotency_retention` | `--idempotency-retention` | `SUBMILLI_IDEMPOTENCY_RETENTION` | seconds | `86400` | How long a keyed execute's response is kept for replay after it completes. `0` keeps only the newest `idempotency_keep_last`. See [Idempotency](/docs/reference/http-api#idempotency). |
| `idempotency_keep_last` | `--idempotency-keep-last` | `SUBMILLI_IDEMPOTENCY_KEEP_LAST` | responses | `3` | A session's newest keyed-execute responses kept for replay whatever their age. `0` keeps each only for `idempotency_retention`. |
| `approval_timeout` | `--approval-timeout` | `SUBMILLI_APPROVAL_TIMEOUT` | seconds, at least 1 | `86400` | How long a call an `ask-human` or `ask-admin` rule matches waits for a decision, under a Blueprint that sets no `approval_timeout`. See [Approvals](/docs/reference/permissions#approvals). |
| `max_embedding_tokens` | `--max-embedding-tokens` | `SUBMILLI_MAX_EMBEDDING_TOKENS` | count, at least 1 | `50M` | Embedding tokens across all runs. Separate from the model-token budgets. |
| `max_execution_embedding_tokens` | `--max-execution-embedding-tokens` | `SUBMILLI_MAX_EXECUTION_EMBEDDING_TOKENS` | count, at least 1 | `2M` | Embedding tokens one run may spend. |
| `max_execution_embedding_requests` | `--max-execution-embedding-requests` | `SUBMILLI_MAX_EXECUTION_EMBEDDING_REQUESTS` | count, at least 1 | `1K` | Provider requests one run's `submilli:embedding` calls may send. |
| `max_embedding_concurrency` | `--max-embedding-concurrency` | `SUBMILLI_MAX_EMBEDDING_CONCURRENCY` | requests, at least 1 | `4` | Provider requests of one embedding call in flight at once. |
| — | — | `SUBMILLI_DENY_WARNINGS` | `1` or unset | unset | Refuse every Package install that has a code warning, whatever the caller asks. |
| `telemetry` | — | `SUBMILLI_TELEMETRY` | boolean | `false` | Report to the Submilli maintainers. See [`telemetry`](#telemetry). |
| `telemetry_include_source` | — | `SUBMILLI_TELEMETRY_INCLUDE_SOURCE` | boolean | `false` | Attach failed programs' source to reports. |
| `usage` | — | `SUBMILLI_USAGE` | boolean | `true` | Send the anonymous daily usage count. The variable turns it off with `0`, `false`, `no`, or `off` and ignores other values. See [`usage`](#usage). |
| `logging.file` | `--log-file` | `SUBMILLI_LOG_FILE` | path | standard output | Append server logs to a file. See [Logs](#logs). |
| `logging.audit.enabled` | — | — | boolean | `true` | Write audit records. See [Audit trail](#audit-trail). |
| `logging.audit.file` | — | — | path | the log's output | Append audit records to a file of their own. |
| `logging.audit.allows` | — | — | `summary`, `all`, or `none` | `summary` | How allowed operations are recorded. |
| `shutdown_grace` | `--shutdown-grace` | `SUBMILLI_SHUTDOWN_GRACE` | seconds | `5` | How long running requests may finish after a stop. See [Shutdown](#shutdown). |
| — | `--health-check` | — | — | — | Probe a running server and exit. See [Health and status](#health-and-status). |

## Precedence

When sources disagree, the most specific wins:

| Rank | Source |
| --- | --- |
| 1 | A flag |
| 2 | A `SUBMILLI_*` variable |
| 3 | The config file |
| 4 | The `HOST` and `PORT` variables, for `bind` and `port` only |
| 5 | The default |

Some settings add up instead. The `network` grants and `mcp_allowed_hosts`
combine across every source, and `allow_unauthenticated` is on when any
source turns it on. For `telemetry`, `false` in the file wins over the
variable. For `usage`, any source that turns it off wins. `SUBMILLI_HOME`
moves the base of every default path (`~/.submilli` when unset).

## Value formats

| Type | Accepted values |
| --- | --- |
| Boolean variable | `1`, `true`, `yes`, or `on`, in any case, mean true. Any other value means false. |
| Boolean in the file | `true` or `false`. |
| Count | A whole number with an optional decimal suffix: `K` (thousand), `M` (million), `B` (billion), or `T` (trillion), case-insensitive, with no space before it. Underscores may separate digits, as in `10_000_000_000`. Fractions and scientific notation are refused. |
| Megabytes, kibibytes | Whole numbers. A megabyte is 1,048,576 bytes and a kibibyte 1,024 bytes. |
| Seconds | Whole numbers. |
| List variable | Comma-separated. Whitespace around each item is ignored. |

An empty variable counts as unset. A variable or flag that is set but
doesn't parse stops the server from starting:

```text
Error: $SUBMILLI_PORT: expected a port number, got `abc`
```

## `bind` and `port`

The defaults, `127.0.0.1` and `8128`, accept connections from the same
machine only. The plain `HOST` and `PORT` variables that hosting platforms
set rank below the config file. `PORT` alone also binds `0.0.0.0`, unless a
flag, a `SUBMILLI_*` variable, the file, or `HOST` names the address.

## TLS

HTTPS is disabled when neither TLS file is set. Setting both `tls.cert_file`
and `tls.key_file` enables HTTPS on the configured port for all endpoints.
Setting only one, invalid PEM, unreadable files, or a key that does not match
the certificate stops startup. Each PEM file is limited to 1 MiB.

```yaml title="server.yaml (fragment)"
tls:
  cert_file: /etc/submilli/server.crt
  key_file: /etc/submilli/server.key
```

Certificates are loaded at startup. Restart to rotate them. The listener limits
pending TLS handshakes to 128 and gives each ten seconds. Authentication and
MCP hostname checks still apply. `--health-check` uses the configured public
key to verify the local HTTPS server, without the CLI trust store or a hostname
check against the loopback probe address. Certificate validity still applies.

## `api_tokens`

Every request except `GET /healthz` carries an API token as
`Authorization: Bearer <token>`. Tokens come from `SUBMILLI_SERVER_TOKEN`,
one `admin` token, and from `api_tokens` in the file. Both may be used. The
server doesn't start without at least one token, unless
`allow_unauthenticated` is on.

| Key | Value |
| --- | --- |
| `name` | A unique name, shown in logs. The token itself never is |
| `role` | `admin` or `user` |
| `token_file` | A file holding the token. Surrounding whitespace is removed |

```yaml title="server.yaml (fragment)"
api_tokens:
  - name: app
    role: user
    token_file: /etc/submilli/app.token
```

A token is at least 32 characters of letters, digits, and `- . _ ~ + /`,
with optional trailing `=`. `openssl rand -hex 32` makes one. The server
keeps only a digest of each token. To rotate one, add an entry with the same
role, restart, move the callers, remove the old entry, and restart again.

| Role | May call |
| --- | --- |
| `user` | What a harness needs: running programs, sessions, the MCP endpoint, and a Blueprint's prompt, Packages, and built-ins ([HTTP API](/docs/reference/http-api)) |
| `admin` | Everything, including Blueprints, secrets, Packages, status, and shutdown |

`allow_unauthenticated` serves every caller that reaches the port, with no
token, and can't be combined with tokens. The server logs a warning when it
runs this way.

## `mcp_allowed_hosts`

The MCP endpoint accepts a request only when its `Host` header is
`localhost`, `127.0.0.1`, or `::1`. Any other answers `403 Forbidden: Host
header is not allowed`. `mcp_allowed_hosts` adds names, each as the client
sends it, with the port when the client includes one:

```yaml title="server.yaml (fragment)"
mcp_allowed_hosts:
  - submilli:8128
```

## Directories

| Setting | Holds | Default |
| --- | --- | --- |
| `blueprint_dir` | Obsolete. | `$SUBMILLI_HOME/server/blueprints` |
| `session_store_dir` | Open sessions' lifecycle records, so sessions and idle timeouts survive a restart. | `$SUBMILLI_HOME/server/sessions` |
| `package_store_dir` | Packages installed with `submilli server packages install`. | `$SUBMILLI_HOME/server/packages` |
| `volume_dir` | `managed-local/<name>` for each `managed-local` volume, `sessions/<session id>` for the files of each session with a `per_session` filesystem, and `ephemeral/` with one directory per run of an `ephemeral` filesystem, deleted when the run ends. `durable-objects/<session-id>/<run-id>/` holds private encrypted effect-history entries, removed during run retirement. | `$SUBMILLI_HOME/server/volumes` |
| `secret_store.dir` | The encrypted secret store. | `$SUBMILLI_HOME/server/secrets` |
| `database_path` + `-last-runs` | Last runs over 64 KiB, one directory per session, deleted when the session ends. | `$SUBMILLI_HOME/server/db/submilli.db-last-runs` |

The server creates each directory it needs, except a `volume_dir` you set,
which must exist when the server starts. On a host where nothing can create it
first, `--create-volume-dir` lets the server create it. Use it only for a
directory on a disk that is always mounted by then. The volume root's
`managed-local/`, `sessions/`, `ephemeral/`, and `durable-objects/` directories are created at
startup and never while the server runs. Without the flag, a disk that isn't
mounted stops the server, or the work that needs it, instead of filling an
empty directory in its place. The server also reads the CLI's Package store, `$SUBMILLI_HOME/packages`,
as a read-only fallback.

## `secret_store`

The secret store holds the values of a Blueprint's `store:` secrets and the
OAuth tokens of MCP logins, encrypted with a key. The key is base64 of 32 bytes, such as
`head -c 32 /dev/urandom | base64`.

| Key | Value |
| --- | --- |
| `dir` | The store's directory |
| `key_file` | A file holding the key |
| `key_env` | The variable holding the key, `SUBMILLI_SECRET_KEY` by default |

`key_file` wins when both are set. Without a key the store is off and secret
commands answer `no secret store is configured on this server`. A key that
can't be read stops the server from starting. Values go in and never come
back out through the API.

The key also encrypts `submilli:session` state and seals `session.list`
cursors. Without a key, session state is stored unencrypted and cursors stop
working when the server restarts. After the key changes, state sealed with
the old key can't be read: a `session.get` of it ends the run, while `has` and
`list` still see it and `set` and `remove` still replace it.

## `volumes`

Named volumes a Blueprint may use as its filesystem root or mount under
`vfs.mounts`. Each entry maps a name to:

| Key | Value |
| --- | --- |
| `kind` | Required. `managed-local`: the server keeps the files at `<volume_dir>/managed-local/<name>`, created on first use. `local-path`: the files are in the directory `path` names, which the server never creates or deletes. |
| `path` | Required for `local-path`, refused for `managed-local`. An absolute path. |
| `access` | `read_write` (default) or `read_only`. A Blueprint can narrow it, never widen it. |
| `size_limit` | Required. A size such as `500MB` or `10GB`, or `unlimited`. Units are binary: `KB` is 1,024 bytes, `MB` 1,024 KB, `GB` 1,024 MB, `TB` 1,024 GB. `B` or no unit means bytes. |

```yaml title="server.yaml (fragment)"
volumes:
  project-memory:
    kind: managed-local
    size_limit: 1GB
```

One `size_limit` covers the volume across every session and Blueprint that
uses it, and the server never deletes a volume's files. A declaration that
is incomplete, overlaps a server directory or another volume, or names one
directory twice stops the server from starting. [Mount a shared
volume](/docs/server/mount-a-shared-volume) shows a volume in use.

## `network`

The server blocks every outbound connection a program causes, through
`submilli:http`, Git, model providers, and MCP servers, from reaching an
internal address, whatever the Blueprint allows. It checks the addresses a
name resolves to, so a public name pointing inside is blocked too.

| Addresses | Blocked unless |
| --- | --- |
| Loopback: `127.0.0.0/8`, `::1` | `allow_localhost` is on, or `allow_ip` covers the address |
| Private: `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10`, `fc00::/7` | `allow_private` is on, or `allow_ip` covers the address |
| Link-local, including the cloud metadata endpoint `169.254.169.254`: `169.254.0.0/16`, `fe80::/10`; broadcast `255.255.255.255`; unspecified `0.0.0.0`, `::` | `allow_ip` covers the address |

| Key | Value |
| --- | --- |
| `allow_ip` | A list of addresses (`10.0.12.7`) or CIDR ranges (`10.0.0.0/24`). An address it covers is always let through. |
| `allow_localhost` | Lets loopback through. |
| `allow_private` | Lets every private range through. |

Grants add up across the flags, variables, and file, and none revokes
another's. A blocked call throws an `Error` the program can catch. Inside a
container, `localhost` is the container itself. Reach a service on the host
or in another container through its address, with `allow_ip`.

## Limits

The `max_*` and `http_max_*` settings bound each run and the server as a whole,
and a Blueprint can't raise them. [Errors and
limits](/docs/reference/errors-and-limits) lists what each one bounds and
what a program sees. [Set limits](/docs/server/set-limits) shows how to
choose them.

## `mcp_oauth`

`mcp_oauth.providers` registers the OAuth client the server logs in as for
MCP servers that need one:

| Key | Value |
| --- | --- |
| `match` | Required. The authorization server's host, such as `github.com`. |
| `client_id` | Required. The client ID. |
| `client_secret` | A literal, `${env.VAR}`, or `${secrets.KEY}` from the secret store, resolved when used. |
| `scopes` | A list of scopes to request. |

```yaml title="server.yaml (fragment)"
mcp_oauth:
  providers:
    - match: github.com
      client_id: Iv1.example
      client_secret: ${secrets.GITHUB_CLIENT_SECRET}
```

## `github_token_file`

A file holding the GitHub token the server sends when it installs Packages,
so installs can reach private repositories. Without it, installs reach only public ones.
The file is read again on every install, so replacing it rotates the token.
[Install private Packages on a server](/docs/server/install-private-packages)
shows it in use.

## `telemetry`

Off by default. When on, the server reports to the Submilli maintainers:

| Reported | When |
| --- | --- |
| Crashes; usage counters (sessions opened, programs run by outcome, Package and built-in lookups, Blueprint changes, calls denied because their approval couldn't be asked, by approver and why); for each failed program, its error `kind` and the first line of its message | `telemetry` is on |
| The failed program's source and its full error, including the backtrace or the diagnostics that quote its lines | `telemetry` and `telemetry_include_source` are both on |
| Client IP addresses, request headers, the hosts of programs' outbound calls | Never |

`telemetry` doesn't control the anonymous usage count. [`usage`](#usage)
does.

## `usage`

On by default. A release build of the server sends an anonymous usage
count when it starts and on each later UTC day it runs: its version, OS, and
CPU architecture, and the short names of the clients whose requests it
accepted, such as `submilli` for the Python SDK. It sends them under a
random install id kept in `$SUBMILLI_HOME/server/usage.json`, which also
holds the client names until they are sent. The first time, the server
prints one line about it to standard error.

These turn it off, and no source turns it back on over another:

- `usage: false` in the config file.
- `SUBMILLI_USAGE` set to `0`, `false`, `no`, or `off`.
- `DO_NOT_TRACK` set to any value other than `0`, `false`, `no`, or `off`.
- A CI variable, such as `CI` set to a value other than `false` or `0`,
  or `GITHUB_ACTIONS`.

```yaml title="server.yaml (fragment)"
usage: false
```

While the count is off, the server writes no `usage.json`, prints nothing
about it, and sends nothing. `submilli usage off` turns off only the CLI's
count. [Usage data](/docs/reference/usage-data) lists each field the server
sends, where it goes, and what it never carries.

## Health and status

`GET /healthz` answers `200` with no token once the process is serving.
`submilli-server --health-check` probes it and exits `0` when the server
answers, reading the address from its own config file and environment, not
the serving process's flags. `GET /v1/status`, with an `admin` token, returns
the bind address, process ID, open sessions, and registered Blueprints.

## Logs

The server logs to standard output at `info` and above. `RUST_LOG` sets the
filter, such as `RUST_LOG=submilli_server=debug`. To append to a file instead:

```yaml title="server.yaml (fragment)"
logging:
  file: /var/log/submilli/server.log
```

`--log-file` overrides `SUBMILLI_LOG_FILE`, which overrides `logging.file`.
The parent directory must exist. An invalid or inaccessible file fails startup.
Existing contents are retained across restarts.

On Unix, `SIGHUP` reopens the configured path after external rotation. If it
fails, the server keeps the old file and reports the error to standard error.
The server does no rotation or retention itself.

Records use logfmt, one event per line, with no ANSI colours. The leading keys
are `ts` (UTC, milliseconds), `level`, `stream=log`, `target`, and `msg`, followed
by event fields. Values are quoted and escaped when needed.

Every program the server runs adds an execution record:

```text
ts=2026-10-03T15:29:46.963Z level=info stream=log target=submilli_server::execute msg="execution finished" blueprint=probe session=e4940e90-2fb3-48df-baea-af505766958f fuel=100000 wasm_fuel=99943 host_fuel=57 memory_peak=65536 wall_ms=19 outcome=fuel_exhausted
```

| Field | Value |
| --- | --- |
| `blueprint` | The Blueprint the program ran under. |
| `session` | The session ID. |
| `fuel` | Fuel consumed, `wasm_fuel` plus `host_fuel`. |
| `wasm_fuel` | Fuel the program's own instructions consumed. |
| `host_fuel` | Fuel the standard library charged for work done on the program's behalf. |
| `memory_peak` | The most memory the run held, in bytes. |
| `wall_ms` | Elapsed milliseconds. |
| `outcome` | `ok`, `fuel_exhausted`, `timeout`, `memory_exhausted`, or `error`. |

## Audit trail

The server writes audit records alongside its log, as logfmt lines with
`stream=audit`. `RUST_LOG` doesn't filter them. They go to the log's
output, or to `logging.audit.file`, which, like the log file, is
appended to and reopened on `SIGHUP`.

```yaml title="server.yaml (fragment)"
logging:
  audit:
    file: /var/log/submilli/audit.log
    allows: summary
```

`allows` decides how operations a program was allowed are recorded.
`summary` writes one record per run for each caller, capability, and
rule, with a count. `all` writes one per operation, and `none` writes none.
Refusals are always recorded one by one. The complete JSON context passed
to a Package or built-in permission check is recorded. Secure the audit
destination accordingly.

Writing a record never stops a run. If the output can't be written, the
server reports it to standard error and keeps serving. [Audit
trail](/docs/reference/audit-trail) lists every record and its fields.

## Shutdown

SIGTERM, SIGINT, `submilli server stop`, and `POST /v1/shutdown` each stop the
server. It stops accepting connections and new request work. Running handlers
continue even if their clients disconnect. Connected clients can receive their
responses while the server drains.

HTTP responses, owned request tasks, and database cleanup share the
`shutdown_grace` deadline. When the deadline expires, unfinished handlers are
cancelled. A second signal skips the remaining wait. Database cleanup can
continue until the process exits.

A disconnect during request-body upload can still cause a read error. Streaming
a response remains tied to its connection.

## Command-line help

<!-- generated:server-cli -->

```text
Submilli HTTP execution server

Usage: submilli-server [OPTIONS]

Options:
      --config <CONFIG>
          YAML config file supplying values for the options below. Any flag passed on the command
          line overrides the corresponding file value. Env: `$SUBMILLI_CONFIG`
      --log-file <PATH>
          Append server logs to this file instead of standard output. The parent directory must
          exist. On Unix, SIGHUP reopens it for external rotation. Env: `$SUBMILLI_LOG_FILE`, which
          outranks the config file
      --bind <BIND>
          Address to bind. Falls back to the `$HOST` env var, or `0.0.0.0` when `$PORT` is set (so
          it's reachable on Render and similar hosts). [default: 127.0.0.1] Env: `$SUBMILLI_BIND`,
          which outranks the config file and `$HOST`
      --port <PORT>
          TCP port to listen on. Falls back to the `$PORT` env var (set by Render and similar
          hosts), then 8128. [default: 8128] Env: `$SUBMILLI_PORT`, which outranks the config file
          and `$PORT`
      --tls-cert-file <PATH>
          Certificate chain PEM file. HTTPS is enabled only when both TLS files are set. Env:
          `$SUBMILLI_TLS_CERT_FILE`
      --tls-key-file <PATH>
          Private key PEM file matching the certificate. Read at startup; restart to rotate. Env:
          `$SUBMILLI_TLS_KEY_FILE`
      --blueprint-dir <BLUEPRINT_DIR>
          Source directory for the one-time blueprint import into SQLite. The directory moves to
          archive/blueprints/ beside its original location. [default: ~/.submilli/server/blueprints
          (override the base with $SUBMILLI_HOME)] Env: `$SUBMILLI_BLUEPRINT_DIR`
      --session-store-dir <SESSION_STORE_DIR>
          Source directory for session JSON import into SQLite; also holds the file-backed
          idempotency ledger. Mount on durable storage. [default: ~/.submilli/server/sessions] Env:
          `$SUBMILLI_SESSION_STORE_DIR`
      --database-path <PATH>
          Server SQLite database file. The parent directory is created at boot. [default:
          ~/.submilli/server/db/submilli.db] Env: `$SUBMILLI_DATABASE_PATH`
      --volume-dir <VOLUME_DIR>
          Durable root for `managed-local` named volumes (`managed-local/<name>`), `per_session`
          workspaces (`sessions/<session id>`) and `ephemeral` scratch (`ephemeral/`). Mount on
          durable storage: named volumes and session files outlive restarts. A path set here must
          already exist. The server does not create it unless given `--create-volume-dir`, so a
          missing mount fails startup. [default: ~/.submilli/server/volumes, created at startup]
          Env: `$SUBMILLI_VOLUME_DIR`
      --create-volume-dir
          Create the volume directory (from `--volume-dir`, `$SUBMILLI_VOLUME_DIR` or `volume_dir`)
          when it is missing, instead of failing startup. For a host where nothing else can create
          the directory before the server starts. Only use it when the directory is on durable
          storage that is always mounted when the server starts: otherwise named volumes and session
          files go to a fresh empty directory in its place. Does nothing when no volume directory is
          set, since the server creates its default one anyway. No config-file key or environment
          variable
      --secret-store-dir <SECRET_STORE_DIR>
          Directory of a secret store from before secrets and MCP OAuth grants were kept in the
          database (one sealed file per secret). When it exists, startup imports it with the
          secret-store key and moves it to `archive/secrets` beside it. Not the CLI's store at
          ~/.submilli/secrets, which `submilli secret put` and `mcp authenticate` fill and `submilli
          run` reads. [default: ~/.submilli/server/secrets] Env: `$SUBMILLI_SECRET_STORE_DIR`
      --package-store-dir <PACKAGE_STORE_DIR>
          Root of the package store that `submilli server packages install` writes to and the
          runtime loads packages from first. Created if absent. Packages published locally with
          `submilli build publish-local` or `submilli install` (~/.submilli/packages) are readable
          as a fallback and never written. [default: ~/.submilli/server/packages] Env:
          `$SUBMILLI_PACKAGE_STORE_DIR`
      --secret-store-key-env <SECRET_STORE_KEY_ENV>
          Name of the env var holding the base64-encoded 32-byte store key. The store enables itself
          when this var is set; it stays off when unset. The key itself is never passed on the
          command line. [default: SUBMILLI_SECRET_KEY] Env: `$SUBMILLI_SECRET_STORE_KEY_ENV`
      --secret-store-key-file <SECRET_STORE_KEY_FILE>
          Path to a file holding the base64-encoded 32-byte store key. Takes priority over
          `--secret-store-key-env` when both are given. Env: `$SUBMILLI_SECRET_STORE_KEY_FILE`
      --allow-localhost
          Permit outbound HTTP to IPv4 + IPv6 loopback. Off by default to block SSRF against
          services on the server host. Additive with the config file: enabling on either side grants
          it. Env: `$SUBMILLI_ALLOW_LOCALHOST` (`1`/`true`/`yes`/`on`), also additive
      --allow-private
          Permit outbound HTTP to all RFC1918 / CGNAT / IPv6-ULA private ranges. Off by default to
          block SSRF against the internal network. Additive with the config file. Env:
          `$SUBMILLI_ALLOW_PRIVATE` (`1`/`true`/`yes`/`on`), also additive
      --allow-ip <IP|CIDR>
          Permit outbound HTTP to a specific address or CIDR range, overriding the default block
          (repeatable). Accepts `1.2.3.4` or `10.0.0.0/24`. Env: `$SUBMILLI_ALLOW_IP`
          (comma-separated), additive with both
      --mcp-allowed-host <HOST>
          Extra `Host` header the MCP endpoint accepts, on top of the loopback defaults (rmcp's
          DNS-rebinding guard); repeatable. Behind a reverse proxy or PaaS, set the host the client
          targets — e.g. `submilli-ai:10000` on Render or `your-app.onrender.com`. Also settable via
          the config file or `$SUBMILLI_MCP_ALLOWED_HOSTS` (comma-separated)
      --shutdown-grace <SECONDS>
          How long in-flight requests may keep running after SIGTERM or SIGINT before their
          connections are dropped; a second signal skips the rest of the wait. Teardown adds up to
          ~1.3s on top, so keep the total under the container runtime's own grace period (Docker
          allows 10s) — overshoot and the drain is SIGKILLed halfway through instead. [default: 5]
          Env: `$SUBMILLI_SHUTDOWN_GRACE`, which outranks the config file
      --max-execution-memory <MEGABYTES>
          Memory one execution may hold live, in megabytes. An allocation that would pass it ends
          the run with `memory exhausted`, instead of growing until the host or the container's own
          limit stops it. This is what makes a container's `--memory` sizeable: budget roughly this
          times peak concurrency. Note that strings are UTF-16, so text costs two bytes per
          character — a 25 MB document needs ~50 MB here. [default: 50] Env:
          `$SUBMILLI_MAX_EXECUTION_MEMORY`, which outranks the config file
      --max-execution-time <SECONDS>
          Execution timeout in whole seconds; 0 disables it. [default: disabled] Starts at imported
          packages' top-level statements; epoch checks may interrupt up to one tick later. Pending
          host calls are not cancelled by this timeout. Env: `$SUBMILLI_MAX_EXECUTION_TIME`, which
          outranks the config file
      --max-execution-fuel <FUEL>
          Fuel one execution may burn, roughly one unit per Wasm instruction; a program that runs
          out ends with `fuel exhausted`. The backstop for a runaway loop when no execution time is
          set. [default: 1000000000000] Env: `$SUBMILLI_MAX_EXECUTION_FUEL`, which outranks the
          config file. Accepts decimal K/M/B/T suffixes and digit separators, e.g. 1T or 10_000
      --max-execution-stack <KIBIBYTES>
          Wasm stack one execution may use, in kibibytes; deeper recursion ends with `call stack
          exhausted`. [default: 512] Env: `$SUBMILLI_MAX_EXECUTION_STACK`, which outranks the config
          file
      --http-max-response-size <MEGABYTES>
          Maximum buffered HTTP response body size for `submilli:http` requests (every verb except
          `download`), in megabytes. Note that response strings are UTF-16 (~2x ASCII bytes in the
          Wasm heap), so raising this may also require raising `--max-execution-memory`. [default:
          50] Env: `$SUBMILLI_HTTP_MAX_RESPONSE_SIZE`, which outranks the config file
      --http-max-download-size <MEGABYTES>
          Default and maximum streaming download size for `submilli:http.download` transfers into
          the VFS, in megabytes. Calls that omit `maxBytes` use this value as both the limit and the
          `max_bytes` context checked by Blueprint rules. [default: 500] Env:
          `$SUBMILLI_HTTP_MAX_DOWNLOAD_SIZE`, which outranks the config file
      --max-llm-tokens <TOKENS>
          Tokens every live execution's `submilli:llm` calls may spend *in total*. This is the
          ceiling on what the server can spend against the operator's provider credential:
          reservations cover the prompt plus the reserved output before dispatch, so a call that
          would push the server past this is refused rather than billed. [default: 20000000] Env:
          `$SUBMILLI_MAX_LLM_TOKENS`, which outranks the config file. Accepts decimal K/M/B/T
          suffixes and digit separators, e.g. 20M or 10_000
      --max-execution-llm-tokens <TOKENS>
          Tokens a *single* execution's `submilli:llm` calls may spend. Bounds one run where
          `--max-llm-tokens` bounds the process, so one program cannot consume the whole server's
          budget. [default: 1000000] Env: `$SUBMILLI_MAX_EXECUTION_LLM_TOKENS`, which outranks the
          config file. Accepts decimal K/M/B/T suffixes and digit separators, e.g. 1M or 10_000
      --max-llm-concurrency <PROMPTS>
          Prompts one `llm.batch` or `llm.texts` dispatches at once. Bounded deliberately: unbounded
          fan-out manufactures the rate-limit errors it then cannot honor a `retry-after` against.
          [default: 4] Env: `$SUBMILLI_MAX_LLM_CONCURRENCY`, which outranks the config file
      --max-suspended-runs <RUNS>
          Runs that may wait on the harness at once, server-wide: each suspended at an application
          tool call (`@tools`), holding its program in memory. [default: 256] Env:
          `$SUBMILLI_MAX_SUSPENDED_RUNS`, which outranks the config file
      --max-last-run-size <MEGABYTES>
          The largest last run a session keeps, in megabytes of its `{result, console, error}` JSON.
          A larger run keeps only its size, and `GET /v1/sessions/{id}/last-run` answers `413`.
          [default: 64] Env: `$SUBMILLI_MAX_LAST_RUN_SIZE`, which outranks the config file
      --idempotency-retention <SECONDS>
          Seconds a keyed execute's response is kept for replay after it completes. Past that, the
          key still refuses to run again, with `idempotency_response_expired`. `0` keeps only the
          newest `--idempotency-keep-last`. [default: 86400] Env: `$SUBMILLI_IDEMPOTENCY_RETENTION`,
          which outranks the config file
      --idempotency-keep-last <RESPONSES>
          How many of a session's newest keyed-execute responses are kept for replay whatever their
          age. `0` keeps each only for `--idempotency-retention`. [default: 3] Env:
          `$SUBMILLI_IDEMPOTENCY_KEEP_LAST`, which outranks the config file
      --approval-timeout <SECONDS>
          Seconds a call an `ask-human` or `ask-admin` rule matches waits for a decision before it
          is denied, under a Blueprint that sets no `approval_timeout`. [default: 86400] Env:
          `$SUBMILLI_APPROVAL_TIMEOUT`, which outranks the config file
      --max-embedding-tokens <TOKENS>
          Tokens every live execution's `submilli:embedding` calls may spend *in total*. Separate
          from `--max-llm-tokens`: embedding and `llm.call` spend against different provider
          credentials and neither can starve the other. [default: 50000000] Env:
          `$SUBMILLI_MAX_EMBEDDING_TOKENS`, which outranks the config file. Accepts decimal K/M/B/T
          suffixes and digit separators, e.g. 50M or 10_000
      --max-execution-embedding-tokens <TOKENS>
          Tokens a *single* execution's `submilli:embedding` calls may spend. [default: 2000000]
          Env: `$SUBMILLI_MAX_EXECUTION_EMBEDDING_TOKENS`, which outranks the config file. Accepts
          decimal K/M/B/T suffixes and digit separators, e.g. 2M or 10_000
      --max-execution-embedding-requests <REQUESTS>
          Outbound provider requests a *single* execution's `submilli:embedding` calls may send.
          [default: 1000] Env: `$SUBMILLI_MAX_EXECUTION_EMBEDDING_REQUESTS`, which outranks the
          config file. Accepts decimal K/M/B/T suffixes and digit separators, e.g. 1K or 1_000
      --max-embedding-concurrency <REQUESTS>
          Provider requests one embedding call sends at once. [default: 4] Env:
          `$SUBMILLI_MAX_EMBEDDING_CONCURRENCY`, which outranks the config file
      --allow-unauthenticated
          Serve the API without authentication: every caller that can reach the port has full
          access. The server otherwise refuses to start until it has a token —
          `$SUBMILLI_SERVER_TOKEN`, which is an admin token, or entries under `api_tokens` in the
          config file. For a server whose network already admits only its own application, and for
          local experiments. Cannot be combined with either source of tokens. Env:
          `$SUBMILLI_ALLOW_UNAUTHENTICATED` (`1`/`true`/`yes`/`on`)
      --health-check
          Probe a running server and exit 0 when it answers, non-zero otherwise — the container
          `HEALTHCHECK`, which has no shell or `curl` to call. The address is resolved from this
          process's own config file and environment, so the probe follows a non-default bind or port
          instead of drifting from it. It cannot see flags given only to the serving process, so a
          container should set the address via `$SUBMILLI_BIND`/`$SUBMILLI_PORT` or `--config`
          rather than `CMD` arguments
  -h, --help
          Print help
  -V, --version
          Print version
```

<!-- /generated:server-cli -->
