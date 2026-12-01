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
  contentHash: "53c5b542691944ea7829761ebf3c44fe20c6ecbed9cb9c030858c767d251eef5"
  confirmedAt: "2026-12-01T19:27:21.398Z"
---

This page describes the anonymous usage count that release builds of
`submilli` and `submilli-server` send. It covers the event and its fields,
when it is sent, what it never carries, where it goes, how to print it and
check whether it is on, and how to turn it off. The count tells the Submilli maintainers how many
installations are in use, on which versions and platforms, and which
clients call a server.

The count is separate from `SUBMILLI_TELEMETRY` and the server's
[`telemetry`](/docs/reference/server-settings#telemetry) setting, which
send crash reports and per-command counters and are off by default.

## The event

An installation sends at most one `runtime_active` event per UTC day. The
CLI's event names the command that sent it:

```json
{
  "api_key": "phc_…",
  "event": "runtime_active",
  "distinct_id": "cf8d054f-609f-48f6-956e-c620a5546cfb",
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
| `properties.version` | The Submilli version, such as `0.6.4` |
| `properties.os` | The operating system, such as `linux`, `macos`, or `windows` |
| `properties.arch` | The CPU architecture, such as `x86_64` or `aarch64` |
| `properties.binary` | `cli` for `submilli`, `server` for `submilli-server` |
| `properties.command` | CLI only. The top-level command, such as `run` or `build`, without subcommands, arguments, or flags |
| `properties.clients` | Server only. The short names of the clients whose requests the server accepted since its previous count, sorted. Empty when there were none |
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

The CLI checks when a command starts. When this installation hasn't been
counted today (UTC), it records the day as counted in its
[state file](#state-files), then sends the event from a background thread
with a 2-second timeout. The command doesn't wait for the event, and a
failure prints nothing. An event that fails, or that the command exits
before sending, is not sent again that day. When several commands start at
once, a lock file lets one of them count the day. `submilli usage` and its
subcommands never send, and neither does the process `submilli playground`
starts to serve the playground.

A server checks once it is listening, and then every 5 minutes. It counts
a day the way the CLI does. At each check it saves the names of new
clients to its state file, so a restart loses at most the last 5 minutes
of them. A server that fails to start sends nothing.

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

`submilli usage show` prints the event `submilli run` would send, and
writes and sends nothing, whether the count is on or off. The event goes
to standard output and the notes to standard error, so the output can be
piped to a JSON tool.

```text
$ submilli usage show
The event `submilli run` sends when the day's count is due. Other commands send their own name as `command`. Nothing was sent.
This install has no id yet, so `distinct_id` is a new one that is not kept.
The count is off, so nothing is sent. See `submilli usage status`.
{
  "api_key": "",
  "event": "runtime_active",
  "distinct_id": "cf8d054f-609f-48f6-956e-c620a5546cfb",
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

A state file that exists but can't be read or parsed, or can't be written,
also keeps the count off. The binary sends nothing and leaves the file as
it is, and `submilli usage status` names the problem. `submilli usage off`
or `submilli usage on` replaces a file the CLI can't read.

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

| File | Holds |
| --- | --- |
| `$SUBMILLI_HOME/usage.json` | The CLI's install id and the last UTC day it counted, or `{"usage":"off"}` |
| `$SUBMILLI_HOME/server/usage.json` | A server's install id, the last UTC day it counted, and the client names it hasn't sent yet |

Each directory also holds `usage.lock`, which lets one process at a time
change its `usage.json`. `SUBMILLI_HOME` is `~/.submilli` when unset
(`%USERPROFILE%\.submilli` on Windows). Without `SUBMILLI_HOME` or a home
directory, nothing is counted. Only a missing `usage.json` starts a new
installation, which gets a new install id and prints the notice again.
