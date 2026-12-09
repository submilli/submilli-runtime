# Roadmap

![Submilli: what’s next](.github/assets/roadmap.svg)

We want agents to carry out longer tasks and recover when things go wrong. These are two areas we plan to build in Submilli Runtime, the open source runtime in this repository. Self-improving business agents and a hosted service have shipped in Submilli Agents, our hosted product. See [Shipped](#shipped).

| [Durability](#durability) | [Submilli Registry](#submilli-registry) |
| :--- | :--- |
| Continue after a fix | Discover and share Packages |

> [!NOTE]
> **Planned direction, no fixed dates.** Scope and order may change. The planned examples below describe intended behavior. See the [documentation](https://submilli.ai/docs/) and [release notes](https://github.com/submilli/submilli-runtime/releases) for what is available today.

---

## Durability

**Continue a program after the agent fixes its code.**

Since v0.5.0, agent runs survive server crashes and restarts, and finished steps are not repeated. See [run recovery](https://submilli.ai/docs/reference/run-recovery/). Next, we want an agent to recover from its own errors.

**Example:** An agent's code fails with an error partway through a task. The agent fixes the code and continues from the point of failure, and the completed work is kept.

We also plan safe retry of interrupted Git and code operations.

External effects need explicit recovery rules. When a service's response is lost, the runtime must distinguish a completed action from one whose outcome is unknown.

---

## Submilli Registry

**Discover, publish, and install Submilli Packages in one place.**

We plan Submilli Registry, a public registry for [Packages](https://submilli.ai/docs/packages), similar to npm. Package authors could publish versioned releases, and developers could find integrations and reuse them in their agents.

**Example:** A developer publishes a Package for a billing API. Another team finds it in the registry, checks its documentation and capabilities, and installs a specific version in their project. Their [Blueprint](https://submilli.ai/docs/blueprints) controls which operations the agent can use.

---

## Shipped

### Submilli Agents (hosted)

**Run agents inside Submilli without operating the servers yourself.**

Submilli Agents is our hosted product. It is built on the same execution foundation as Submilli Runtime. Agents run inside Submilli under the rules you set, with approvals and audit views. It has a limited free tier. Submilli Agents Enterprise can also run in your own cloud account. See [submilli.ai](https://submilli.ai/).

Submilli Runtime stays open source, free, and self-hosted.

---

### Self-improving business agents

**Run known flows as saved code, and call the model for new cases.**

This shipped in Submilli Agents, the hosted product. It is not part of Submilli Runtime, the open source runtime in this repository.

A learner agent reviews an agent's runs. Today it runs on a schedule, nightly. It proposes saved code, called Functions, and changes to the agent's instructions and triggers. A space admin approves each proposal. Approved code starts on trial, and the model reviews each result. After the trial, the code runs on its own.

After that, a matching run started by a schedule or webhook runs the saved code with no call to the agent's model. If the code fails, the model finishes the run. Chat runs still start with the model. New cases still go to the model.

**Example:** A support agent handles refund requests that arrive by webhook. The learner sees the same steps repeat and proposes a Function, and an admin approves it. After its trial, matching requests run that code, and a request it does not cover goes to the model.

---

### Ask human

**Pause for a person's approval, then continue.**

Since v0.6.0, a [Blueprint](https://submilli.ai/docs/blueprints) rule with the `ask-human` or `ask-admin` action pauses the matching call until the person in the conversation, or an administrator, decides. An approval applies to that one call. A refusal leaves the call unexecuted, and so does a wait that times out. A server with its audit trail on records each decision.

Approvals work for runs over the HTTP session API and in `submilli run` at a terminal. Some calls cannot wait and are denied instead, including calls in runs over MCP or `POST /v1/execute`, and `git.*` calls. See [permissions](https://submilli.ai/docs/reference/permissions/) for the full list.

**Example:** A Blueprint can allow small refunds automatically and require approval for larger ones.

Next, we want an agent to ask a person for missing information and continue with the answer.

---

## Help shape the work

Tell us which planned area would help you ship, and what you need it to do. Share a use case in a [GitHub issue](https://github.com/submilli/submilli-runtime/issues).
