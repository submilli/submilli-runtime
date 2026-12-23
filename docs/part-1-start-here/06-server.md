---
product: runtime
docType: explanation
title: "The server"
description: "What submilli-server is and why it is built the way it is: an isolated WebAssembly instance per run instead of a microVM, and what it does with a program."
slug: server
sidebar:
  order: 6
---

`submilli-server` is the process that runs the agent's programs. It is one
long-lived service that holds your Blueprints, Packages, and secrets. For
each run it builds the environment a Blueprint describes, runs the program
inside, and answers every check from that Blueprint.

Submilli Runtime gives each program its own WebAssembly instance and
virtual filesystem. Sandboxes share one server process, so the server
does not boot a VM or container for each run. You can limit the memory
and compute each instance uses.

In the quickstart you started the server, registered a Blueprint, and sent
it two programs. This chapter covers what happened in between.

## What happens to a program

<!-- video:works -->

Your application, or your agent framework, sends the server three things:
the program's source, the name of a Blueprint, and values for the
Blueprint's variables. The server then does four things.

1. **Compile.** The server parses and type-checks the source and compiles it
   to WebAssembly, a binary format designed for running code in isolation.
   A program with a type error never starts. Generated programs are compiled
   on every request. Packages are compiled once, when you install them.
2. **Create an instance.** Each run gets its own instance and memory, the
   environment the Blueprint describes, and sees nothing left by an earlier
   run, apart from the file area or session state a Blueprint can grant.
3. **Run `main`.** The program runs inside the server process. Whenever it
   calls an operation that touches the outside world, the runtime consults
   the Blueprint first.
4. **Return.** The value `main` returns is the result. A successful run
   returns only that value. The logs stay on the server for the framework
   to fetch with another tool call. A failed run returns the error and the
   logs.

## Limits

The server lets you bound each instance, as you would size a microVM or put a container in a cgroup. Limits keep one runaway program from starving the others, cap what a run can cost, and stop a loop that never ends, which is one of the programs an agent will write. Around an instance you can set:

- **Memory** it may allocate.
- **Fuel**, the instructions it may execute. Fuel is a CPU quota counted in
  work done, so the same program stops at the same point
  however busy the server is.
- **Time**, for callers that have a timeout of their own.
- **Call depth**, for recursion.
- **Files**, the size of what a session may keep.
- **Network**. By default, the server refuses connections to private
  addresses, loopback, the private ranges, and link-local, which covers the
  cloud metadata endpoint that hands out credentials, whatever a Blueprint
  allows.

A run that passes a limit stops with an error the model can read. The
limits belong to the operator. A Blueprint can cap its own files and narrow
with filters, but it can't raise them.

## When a program fails

WebAssembly contains the failure. A program's memory belongs to its
instance, and the program can't address anything outside it. When a run
does something it can't continue from, such as allocating past its memory
limit, recursing past its stack, burning its fuel, or any other WebAssembly
trap, the instance stops and that run ends with an error. The process and
all other runs carry on. Four programs sent to one server, one after
another:

| The program | What came back |
| --- | --- |
| Allocates a million megabyte strings | `memory exhausted` |
| Recurses without end | `call stack exhausted` |
| Loops without end | `fuel exhausted` |
| Returns a string | `still serving` |

## MCP

The server exposes MCP, the protocol agent frameworks use to call tools,
with one endpoint per Blueprint: `/mcp/<blueprint>`. Point your harness at
it and the agent gets Submilli as a set of tools: run a program, look up
Packages, read the session's files. An application that would rather build
those tools itself, as the quickstart's did, uses the HTTP API instead.

## Availability

A session lives on one server. Its record and files are on that server's
disk, so the server needs no database beside it. Run
several servers for capacity, and route each session to the server that
opened it. A restart keeps every session. While a server is down, its
sessions wait for it, and the others keep serving. To resume interrupted runs
without repeating finished steps after a restart, turn on
[durable execution](/docs/runtime/reference/run-recovery/) (off by default).

## In production

The server is the part of Submilli you run in production, and the part
your application or harness connects to. It runs beside your application:
as a process on the same machine, as a container with Docker Compose, as a
pod in your Kubernetes cluster with the Helm chart, or on a container host
such as Render.

Next: [your application](/docs/application), which opens the session
and hands the agent its tools.
