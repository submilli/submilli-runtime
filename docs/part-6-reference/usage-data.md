---
title: "Usage data"
description: "The anonymous daily usage count submilli and submilli-server send: each field of the event, when it is sent, what it never carries, where it goes, how to print it and check whether it is on, each way to turn it off, and its state files."
slug: reference/usage-data
docType: reference
# The `submilli usage` output was captured from a debug build of 0.6.4
# without a usage key, so its `api_key` is empty and the count reads as off.
# The server event follows the payload the unit test
# `the_server_event_carries_only_the_listed_properties` checks.
sidebar:
  order: 16
authorship:
  label: ai-generated
  confirmed: true
  contentHash: "978beda1fab9233d4630ecc62a4d4254a0fcf144e68525d4dfb0337f0c134e0f"
  confirmedAt: "2026-12-01T19:27:21.398Z"
---

Release builds of `submilli` and `submilli-server` send an anonymous usage
count, which tells the Submilli maintainers how many installations are in
use, on which versions and platforms, and which clients call a server.

The count is separate from `SUBMILLI_TELEMETRY` and the server's
[`telemetry`](/docs/reference/server-settings#telemetry) setting, which
send crash reports and per-command counters and are off by default.

## The event

PostHog stores at most one `runtime_active` event per installation and UTC
day. The CLI's event names the command that counted the day:

```json
{
  "api_key": "phc_…",
  "event": "runtime_active",
  "distinct_id": "cf8d054f-609f-48f6-956e-c620a5546cfb",
  "uuid": "5b0e2f8c-91d4-4c3a-a6e7-2f4d8b1c9e30",
  "timestamp": "2026-12-01T08:14:52.117Z",
  "properties": {
    "version": "0.6.4",
    "os": "linux",
    "arch": "x86_64",
    "binary": "cli",
    "command": "run",
    "first_run": true,
    "schema_version": 1,
    "$process_person_profile": false,
    "$geoip_disable": true
  }
}
```

A server's event lists its clients in place of a command:

```json
{
  "api_key": "phc_…",
  "event": "runtime_active",
  "distinct_id": "6f1c2a0e-3b8d-4e47-9a51-0d2c7e9b4f13",
  "uuid": "a3e0f5d2-7c41-4b9e-8f26-5d1b9c0e4a77",
  "timestamp": "2026-12-01T00:04:12.508Z",
  "properties": {
    "version": "0.6.4",
    "os": "linux",
    "arch": "x86_64",
    "binary": "server",
    "clients": ["@submilli/sdk", "submilli"],
    "first_run": false,
    "schema_version": 1,
    "$process_person_profile": false,
    "$geoip_disable": true
  }
}
```

| Field | Value |
| --- | --- |
| `api_key` | The public key of the PostHog project the count goes to, compiled into release builds. Empty in a build without one, which sends nothing |
| `event` | `runtime_active` |
| `distinct_id` | The install id, a random version 4 UUID generated once and kept in the [state file](#state-files). It is derived from nothing on the machine, the user, a path, or the network |
| `uuid` | The event's id, a random version 4 UUID made when the day is counted |
| `timestamp` | When the day was counted, in UTC to the millisecond. The binaries send no `sent_at`, so PostHog stores this time as it is |
| `properties.version` | The Submilli version, such as `0.6.4` |
| `properties.os` | The operating system, such as `linux`, `macos`, or `windows` |
| `properties.arch` | The CPU architecture, such as `x86_64` or `aarch64` |
| `properties.binary` | `cli` for `submilli`, `server` for `submilli-server` |
| `properties.command` | CLI only. The top-level command that counted the day, such as `run` or `build`, without subcommands, arguments, or flags |
| `properties.clients` | Server only. The short names of the clients whose requests the server accepted between its previous day's event and this one, sorted. Empty when there were none |
| `properties.first_run` | `true` in the first event an installation sends |
| `properties.schema_version` | `1` |
| `properties.$process_person_profile` | `false`. PostHog records the event without creating a person profile |
| `properties.$geoip_disable` | `true`. PostHog looks up no location from the request's IP address |

### Client names

A server reads the product names in each accepted request's `User-Agent`
header, keeps the short name below, and drops the header.

| Short name | Product in the `User-Agent` |
| --- | --- |
| `submilli` | `submilli-python`, the Python SDK |
| `@submilli/sdk` | `submilli-typescript`, the TypeScript SDK |
| `langchain-submilli` | `langchain-submilli` |
| `openai-agents-submilli` | `openai-agents-submilli` |
| `@submilli/ai-sdk` | `@submilli/ai-sdk` |
| `@submilli/mastra` | `@submilli/mastra` |
| `claude-agent-sdk` | `claude-agent-sdk` |
| `submilli-cli` | `submilli-cli`, which `submilli server` commands send |
| `other` | Any other product, or no `User-Agent` |

When a `User-Agent` names an integration and the SDK it is built on, the
integration's name is kept. Requests to routes that need no token, such as
`/healthz`, and requests the server refuses for their token are not
counted.

## When it is sent

The CLI checks when a command starts. When this installation hasn't
counted today (UTC), it saves the day's event in its
[state file](#state-files), then sends it from a background thread with a
2-second timeout. When several commands start at once, a lock file lets one
of them count the day. A failure prints nothing.

When PostHog answers a send with a 2xx status, the binary records the event
as confirmed in the state file and sends nothing more that day. Until then,
a later command the same day sends the event again, at least 2 seconds
after the day was counted and at most once a minute. Each send of the
day's event is the one the state file saved when the day was counted, with
the same `uuid`, `timestamp`, and properties, even from a binary of another
version. Only `api_key`, `$process_person_profile`, and `$geoip_disable`
come from the binary that sends it, never from the state file. PostHog keeps
one event for a `uuid`, `event`, `distinct_id`, and UTC date, so it stores
the first send that reaches it and drops the others. A command can exit
after PostHog accepted its send and before it records the event as
confirmed. A later command then sends the event again, and PostHog drops
that send. An event that isn't confirmed within its UTC day is never sent
again.

A command that sends the event, the first time or again, waits for the send
when it exits, for up to 300 ms. The wait ends when the send does, so a
command that ran longer than the send doesn't wait. Before such a command
runs, the CLI saves the state file and syncs it to disk. The first command
of a day, and, until PostHog confirms the event, at most one command a
minute, takes up to 300 ms longer, plus the time that save takes.
`submilli usage` and its subcommands never send, and neither does the
process `submilli playground` starts to serve the playground.

A binary counts nothing while its clock reads a day before the day the
binary was built, as at boot after the clock lost its time. A count then
would claim a past day, and the real day again once the clock is right. A
state file can hold a day more than a day ahead of the clock, saved while
the clock was set ahead. The next command, or a server's next check, counts
today in its place.

A server checks once it is listening, and then every 5 minutes. It counts
a day and sends an unconfirmed event again the way the CLI does. At each
check it saves the names of new clients to its state file, so a restart
loses at most the last 5 minutes of them. A server that fails to start
sends nothing.

The first time an installation counts, it prints one line to standard
error. The CLI prints:

```text
Submilli sends an anonymous daily usage count (version, OS, CPU architecture, command name). Turn it off with `submilli usage off`, SUBMILLI_USAGE=0 or DO_NOT_TRACK=1. Details: https://submilli.ai/docs/reference/usage-data
```

The server prints:

```text
Submilli sends an anonymous daily usage count (version, OS, CPU architecture, client names). Turn it off with `usage: false` in the server config, SUBMILLI_USAGE=0 or DO_NOT_TRACK=1. Details: https://submilli.ai/docs/reference/usage-data
```

## What is never sent

The event holds the fields in [The event](#the-event) and nothing more. It
carries none of these:

- Program source, Blueprints, Packages, prompts, model output, or secrets.
- File paths, command arguments, flags, or environment variables.
- Hostnames, usernames, or the server's address.
- The `User-Agent` header or any other request header.
- An id derived from the machine, the user, or the network.

## Where it goes

The binaries post the event to PostHog's capture endpoint,
`https://us.i.posthog.com/i/v0/e/`, in Submilli's dedicated "Runtime usage"
project. PostHog receives the connection's IP address with the request, as
any server does, and the project's settings discard client IP addresses
before events are stored.

## Print the event

`submilli usage show` prints the event `submilli run` would send on a new
day, and writes and sends nothing, whether the count is on or off. Its
`uuid` and `timestamp` are made for the output and not kept. The event goes
to standard output and the notes to standard error, so the output can be
piped to a JSON tool. The note that the count is off covers what `show` can
read: the variables, the setting, and a state file it can't read. Whether
the binary can save in its state directory takes a write to find out, so
only `submilli usage status` checks it.

```text
$ submilli usage show
The event `submilli run` sends when the day's count is due. Other commands send their own name as `command`. Nothing was sent.
This install has no id yet, so `distinct_id` is a new one that is not kept.
The count is off, so nothing is sent. See `submilli usage status`.
{
  "api_key": "",
  "event": "runtime_active",
  "distinct_id": "d887338c-0c2b-4cdb-ba63-b12c2176c3f1",
  "uuid": "453c2679-1e2b-411a-bdee-cd95d57e9853",
  "timestamp": "2026-12-01T21:37:31.342Z",
  "properties": {
    "version": "0.6.4",
    "os": "linux",
    "arch": "x86_64",
    "binary": "cli",
    "command": "run",
    "first_run": true,
    "schema_version": 1,
    "$process_person_profile": false,
    "$geoip_disable": true
  }
}
```

## Check whether it is on

`submilli usage`, or `submilli usage status`, shows whether the count is
on, each reason it is off, the install id, and the state file:

```text
$ submilli usage
usage count: off
  this build has no usage key (builds from source have none)
install id: none
state file: /home/dana/.submilli/usage.json
details: https://submilli.ai/docs/reference/usage-data
```

## Turn it off

Any one of these turns the count off, and none turns it back on over
another.

| Switch | Applies to | Value that turns it off |
| --- | --- | --- |
| `submilli usage off` | The CLI, for its state directory | Saves `{"usage":"off"}` in `usage.json` and forgets the install id. `submilli usage on` removes it, and the next count starts a new install id |
| `usage` in the server's config file | That server | `false`. See [Server settings](/docs/reference/server-settings#usage) |
| `SUBMILLI_USAGE` | The CLI and the server | `0`, `false`, `no`, or `off`. Other values change nothing |
| `DO_NOT_TRACK` | The CLI and the server | Any value other than an empty one, `0`, `false`, `no`, or `off` |
| `CI`, `GITHUB_ACTIONS`, `GITLAB_CI`, `BUILDKITE`, `CIRCLECI`, `TRAVIS`, `JENKINS_URL`, `TF_BUILD`, `TEAMCITY_VERSION`, `BITBUCKET_BUILD_NUMBER`, `CODEBUILD_BUILD_ID`, `DRONE` | The CLI and the server | Any value other than an empty one, `0`, `false`, `no`, or `off` |
| A build without a usage key | That build | See [Builds from source](#builds-from-source) |

The binaries compare these values in any case and ignore spaces around
them. A value that isn't valid UTF-8 counts as set.

While the count is off, the binary writes no state file, prints no notice,
and sends nothing. `submilli usage off` writes only the off setting.
`submilli usage off` doesn't turn off a server's count, even one on the
same machine. A server has its own state file and its `usage` setting.

The count also stays off while the state file exists but can't be read or
parsed, and while the binary can't save the day in its state directory.
It can't save there when the directory's path is a file, when the directory
or its `usage.lock` can't be written (after `sudo` created them, or on a
read-only file system), or on Windows when `usage.json` is read-only. The
binary sends nothing and leaves the files as they are.
`submilli usage status` names the problem, and a server logs one warning
about it when it starts. `submilli usage off` or `submilli usage on`
replaces a state file the CLI can't read, when it can save in the
directory. A server starts over once its unreadable `usage.json` is
removed.

## Builds from source

The usage key is compiled in from the `SUBMILLI_USAGE_KEY` environment
variable when the binary is built, and release builds set it. A binary
built without it, such as one from `cargo build` in a clone of the
repository, sends nothing and reports `this build has no usage key` in
`submilli usage`.

## SDKs and integrations

The Python and TypeScript SDKs and the integration packages send no usage
data of their own. A server counts their requests by short name in its
event's `clients`, as [Client names](#client-names) lists.

## State files

Each binary keeps its usage state in a state directory. The CLI's is
`$SUBMILLI_HOME`, or `~/.submilli` when it is unset, and a server's is
`server` in the CLI's. `~` is `$HOME` on Linux and macOS, and
`%USERPROFILE%` on Windows.

| Binary | Linux and macOS | Windows |
| --- | --- | --- |
| `submilli` | `$SUBMILLI_HOME/usage.json`, or `$HOME/.submilli/usage.json` | `%SUBMILLI_HOME%\usage.json`, or `%USERPROFILE%\.submilli\usage.json` |
| `submilli-server` | `$SUBMILLI_HOME/server/usage.json`, or `$HOME/.submilli/server/usage.json` | `%SUBMILLI_HOME%\server\usage.json`, or `%USERPROFILE%\.submilli\server\usage.json` |

Without `SUBMILLI_HOME` or a home directory, nothing is counted. The usage
state never falls back to a temporary directory, whose cleanup would forget
`submilli usage off`. On Windows without `SUBMILLI_HOME`, it can sit apart
from the CLI's other state, which goes to `%HOME%\.submilli` when `HOME` is
set and to `%TEMP%\submilli` otherwise.

| File | Holds |
| --- | --- |
| `usage.json` | `install_id`, and the latest day's event in `last_event`: its `uuid`, `claimed_at` (when the day was counted, sent as `timestamp`), the `properties` each send carries other than the two that start with `$`, `resent_at` (when it was last sent again), and `confirmed` (whether PostHog confirmed it). `{"usage":"off"}` after `submilli usage off` |
| `server/usage.json` | The same for a server, and in `clients` the client names it hasn't sent yet |
| `usage.lock` | Beside each `usage.json`, so one process at a time changes it |
| `usage.json.tmp` | Beside each `usage.json` while a save writes it, before the save renames it over `usage.json`. A save cut off when its process exits can leave it, and the next save replaces it |

Only a missing `usage.json` starts a new installation, which gets a new
install id and prints the notice again.

Binaries of other versions read the same `usage.json`. A binary sends a
saved event with any properties a later version added, and reads a missing
property as empty, `false`, or `0`. It drops a saved property whose name
starts with `$`, which PostHog would read as a setting. When it can't read
the saved event, such as one with a property of another type, it keeps the
event as it is and never sends it. It counts the next day as usual, or at
once when even the event's `claimed_at` can't be read.
