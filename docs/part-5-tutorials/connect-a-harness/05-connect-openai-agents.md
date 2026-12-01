---
title: "Connect OpenAI Agents"
description: "Connect an OpenAI Agents SDK application to a registered Submilli Blueprint with openai-agents-submilli."
slug: tutorials/connect-openai-agents
docType: how-to
sidebar:
  order: 5
authorship:
  label: ai-assisted
  confirmed: true
  contentHash: "7ea48cba1c458f4bccb06727694a89793976f9ab26962cb94c2f1fd7330353d6"
  confirmedAt: "2026-10-05T13:01:53.009Z"
---

## Use your coding agent

Choose an icon to open a prefilled prompt. Select your project, review, and send.

```text agent-prompt
Read https://submilli.ai/docs/tutorials/connect-openai-agents/ as the source for this setup.

Inspect my project and follow this guide to create agent.py.
Reuse valid local Submilli connection settings and provider credentials. If
SUBMILLI_SERVER, SUBMILLI_SERVER_TOKEN, or SUBMILLI_BLUEPRINT is missing, ask
for that value or its local configuration source. Do not invent values,
expose secrets, create a Blueprint, or change the server. Ask for missing
provider credentials without printing them. Install only the
missing dependencies shown in this guide. Preserve its tool restrictions and
session cleanup. Prepare the file without running it or making a model request.
Leave the files ready for the exact Try it out command.
```

After setup, [try it out](#try-it-out).

## Set up manually

The files read this terminal's environment; they do not automatically load
`.env` files. Use your running server's base URL and registered Blueprint.
Replace these values before running the files:

```sh
export SUBMILLI_SERVER='your-server-base-url'
export SUBMILLI_SERVER_TOKEN='your-server-token'
export SUBMILLI_BLUEPRINT='your-registered-blueprint'
export OPENAI_API_KEY='your-openai-api-key'
```

Connect an OpenAI Agents SDK application to Submilli and check the connection
with a small arithmetic program. The application closes the server session
when the conversation ends. You need Python 3.11 or later, `submilli-server` 0.4.1 or later, an
OpenAI API key, and a Blueprint already registered on your server. For this
example, use a Blueprint with no required variables. The calculation does not
need Package or tool permissions.

Start the [server](/docs/server/run-the-server), [create a Blueprint with no
grants](/docs/blueprints/start-a-blueprint#start-from-nothing-allowed), and
[register it](/docs/server/register-a-blueprint#register-it) before running this
example. Keep `SUBMILLI_SERVER_TOKEN` exported in the shell where you run this
example.

If your Blueprint requires variables or harness secrets, pass them with the
toolkit's `variables=` and `secrets=` callables, which read the `context` you
pass to `Runner.run`. The values are bound when the session opens, and the
model cannot set them. The [`openai-agents-submilli` toolkit reference](https://github.com/submilli/submilli-python/tree/main/packages/openai-agents-submilli#toolkit-reference)
describes the binding options.

### Install the integration

Create a project and install the Submilli toolkit, which installs the OpenAI
Agents SDK with it:

```sh
mkdir openai-agents && cd openai-agents
python3 -m venv .venv
. .venv/bin/activate
pip install openai-agents-submilli
```

### Write the agent

Create `agent.py` in the project directory and paste the code below:

```python title="agent.py"
import asyncio
import os
import sys
import uuid

from agents import Agent, Runner
from openai_agents_submilli import SubmilliTools
from submilli import AsyncSubmilli

prompt = " ".join(sys.argv[1:])
if not prompt.strip():
    raise SystemExit("Usage: python agent.py '<message>'")


async def main() -> None:
    async with AsyncSubmilli() as client:
        submilli = SubmilliTools(
            blueprint=os.environ["SUBMILLI_BLUEPRINT"], client=client,
        )
        agent = Agent(
            name="submilli-agent",
            model="gpt-5-mini",
            instructions="Use Submilli to run the requested TypeScript code.",
            tools=submilli.tools,
        )
        conversation_id = str(uuid.uuid4())
        try:
            result = await Runner.run(
                agent, prompt,
                context={"conversation_id": conversation_id}, max_turns=20,
            )
            for item in result.new_items:
                if item.type == "tool_call_output_item":
                    print(f"Submilli tool result: {item.output}", file=sys.stderr)
            print(result.final_output)
        finally:
            await submilli.aclose_conversation(conversation_id)


if __name__ == "__main__":
    asyncio.run(main())
```

`AsyncSubmilli` reads the server address from `SUBMILLI_SERVER` or uses
`http://127.0.0.1:8128`, and reads the token from `SUBMILLI_SERVER_TOKEN`.
Before the first model call, `SubmilliTools` fetches the tool descriptions for
the Blueprint from the server.

The toolkit reads `conversation_id` from the `context` you pass to
`Runner.run`. The model does not see this context. Programs in one
conversation share a server session, and later turns that pass the same id
reuse it. `aclose_conversation` closes that session in the `finally` block.
The `async with` block closes the HTTP client. To keep sessions across restarts
of your application, give the toolkit a `store`, as the
[sessions reference](https://github.com/submilli/submilli-python/tree/main/packages/openai-agents-submilli#sessions-retries-and-results)
describes.

`tools=submilli.tools` gives the model only Submilli's tools. Keep application
tools out of `Agent.tools` if their calls must pass through Blueprint
permissions. The agent calls tools there directly, and those calls bypass
Submilli. `max_turns` bounds the model's agent loop.

## Try it out

Run this from the project directory with the setup environment active:

```sh
python agent.py \
  'Run this program through Submilli and report its result:
export function main(): number { return 2 + 2; }'
```

The agent should make a `submilli__typescript__execute` tool call and print
its result on standard error. The final answer should contain:

```text
4
```

The model passed the supplied program to Submilli, which compiled and ran it in the
registered Blueprint's session. Check the printed tool result and
the final answer to confirm that the connection completed.

You now have an OpenAI Agents SDK application that runs programs under an
already registered Blueprint and closes the server session when the
conversation ends. For the same connection through another harness, see the
[Deep Agents](/docs/tutorials/connect-deepagents) tutorial.

## Use application tools

<a id="your-tools-in-programs"></a>

To reuse application tools under Blueprint permissions, pass your function
tools to `SubmilliTools`'s `ptc` parameter. Submilli programs can
call them, and the toolkit does not expose them directly to the model.
Keep them out of `Agent.tools`. Adding the same tools there creates a direct
path that bypasses Submilli.

Each call from a program runs as an ordinary tool call of the SDK, with your
run's context. A tool created with `needs_approval` pauses the run at each call
a program makes to it. The run result's `interruptions` holds the call. You
approve or reject it on the run state and run again, as for a direct tool
call. The [harness tools overview](/docs/tutorials/connect-a-harness#call-harness-tools-from-programs)
describes the shared lifecycle. The [`openai-agents-submilli` reference](https://github.com/submilli/submilli-python/tree/main/packages/openai-agents-submilli#application-tools)
covers the integration contract.
