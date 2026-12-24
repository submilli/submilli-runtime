---
title: Submilli Runtime
slug: ""
docType: explanation
product: runtime
description: The runtime for the code your agent writes, under rules you set.
hero:
  title: Submilli Runtime
  tagline: >-
    Submilli Runtime runs your agent's programs in a sandbox.
    It checks each permission-gated call against the rules you set.
  actions:
    - text: Run a local program
      link: /docs/runtime/quickstart/
      variant: primary
    - text: Install the CLI and server
      link: /docs/runtime/install/
      variant: secondary
    - text: Understand how Runtime works
      link: /docs/runtime/why/
      variant: secondary
    - text: Define tool access in a Blueprint
      link: /docs/runtime/blueprints/
      variant: secondary
    - text: Connect your agent framework
      link: /docs/runtime/tutorials/connect-a-harness/
      variant: secondary
---

Submilli Runtime is free and open source under Apache-2.0. You host it yourself
and connect your own agent framework.

## What Runtime does

| When | Runtime |
| --- | --- |
| A program starts | Gives it its own WebAssembly sandbox. By default it has no direct network or host file access |
| The program calls a tool | Checks the call and its arguments against your [Blueprint](/docs/runtime/blueprints/), a YAML file of rules. By default, a call with no matching rule is denied |
| A rule [asks for approval](/docs/runtime/reference/permissions/#approvals) | Pauses the call until someone decides, in HTTP sessions and in `submilli run` at a terminal. The MCP endpoint and `POST /v1/execute` deny it |
| The server restarts | Keeps the session, but ends any run in progress. To resume runs without repeating finished steps, [turn on durable execution](/docs/runtime/reference/run-recovery/). It is off by default |

## Install

```sh
curl -fsSL https://submilli.ai/install.sh | sh
```

This installs the CLI and the server on macOS or Linux. The
[install guide](/docs/runtime/install/) has the Windows command and the next steps.

## Runtime or Submilli Agents

[Submilli Agents](/docs/) is the managed product that runs on this runtime.

| Topic | Submilli Runtime | Submilli Agents |
| --- | --- | --- |
| Choose it when | You already have an agent framework and want a sandbox and rules for its code | You want chat, schedules, approvals and learning in one place |
| Where it runs | Your own servers | Submilli's cloud by default. Bring your own cloud (BYOC) is optional on Enterprise |
| Learning | Not included | Turns repeated work into code your team approves |
| After a server restart | Finished steps are not repeated once you turn on durable execution | Finished steps are not repeated. Durable execution is on by default |
| Price | Free, Apache-2.0 | Pay as you go, free to try with 100 trillion CPU operations. Enterprise has a $5,000/month minimum, metered by compute, and adds optional BYOC, self-hosted code execution and model-free (deterministic) agents. [See pricing](https://submilli.ai/pricing/) |

Read [why agent-written code needs rules](/docs/runtime/why/), then follow the
[quickstart](/docs/runtime/quickstart/) to run a program and watch a rule block a call.
