<p align="center">
  <img src="docs/assets/home/banner.svg" width="100%" alt="O-Machine — Your personal AI agent, yours to shape.">
</p>

<p align="center">
  <a href="#get-started"><strong>Get Started</strong></a> ·
  <a href="apps/homie/README.md">Homie</a> ·
  <a href="deploy/README.md#installing--upgrading-extensions-at-runtime">Extensions</a> ·
  Paper&nbsp;<sub>Coming&nbsp;Soon</sub>
</p>

<picture>
  <source media="(max-width: 620px)" srcset="docs/assets/home/principles-compact.svg">
  <img src="docs/assets/home/principles.svg" width="100%" alt="Always Present — One agent remembers you across devices and keeps working while you’re away. Never Blocked — Keep talking while your agent works. One message can redirect several tasks at once. Extensible by Design — Teach your agent a skill, connect your tools, or let a device tell it when to act.">
</picture>

## Meet your agent

Close the chat window and O-Machine keeps working. Reach the same agent from your [terminal](deploy/README.md#installing-the-client-cli-deployinstallsh) or drop a file onto [Homie](apps/homie/README.md), its desktop companion.

<p align="center">
  <picture>
    <source media="(max-width: 620px)" srcset="docs/assets/home/homie-compact.png">
    <img src="docs/assets/home/homie.png" width="100%" alt="In the terminal, you ask to keep your mornings free until ten when traveling. Later, Homie suggests visiting the garden at 10:30, after a slow breakfast.">
  </picture>
</p>

With [Memory](extensions/memory/) enabled, a preference you share in the terminal can shape next week’s suggestions in Homie. Each device keeps its own chat history.

## A change of plans

While O-Machine plans two trips in parallel, you change your mind.

<p align="center">
  <picture>
    <source media="(max-width: 620px)" srcset="docs/assets/home/trips-compact.svg">
    <img src="docs/assets/home/trips.svg" width="100%" alt="Plan five days in Tokyo. And five days in Rome. Actually, skip both itineraries. Compare fall weather and prices in three bullets.">
  </picture>
</p>

<p align="center">
  <img src="docs/assets/o-machine-icon.png" width="48" align="middle" alt=""> &nbsp;
  <strong>Both drafts stop. You get just the comparison.</strong>
</p>

<details>
<summary>How does one message redirect both plans?</summary>

O-Machine works on two branches of the same conversation in the foreground. Your follow-up cancels both drafts. The agent reads all three messages together and sends a single reply.

[How it works](docs/decisions/0030-concurrent-foreground-trajectory-execution.md) · [Travel scenario](evals/src/om_eval/suites/concurrency.py#L203-L268)

</details>

## Get started

On Linux or macOS with Docker Compose v2, run the setup wizard.

```sh
git clone https://github.com/EricSanchezok/o-machine.git
cd o-machine
./deploy/setup.sh
```

Follow the pairing instructions for [Homie](apps/homie/README.md) or the [CLI](deploy/README.md#installing-the-client-cli-deployinstallsh). [Choose a model](skills/omachine-ops/references/models-and-config.md#llm-providers--failover-routes) and start chatting.

[Deployment guide](deploy/README.md) · [Setup with a coding agent](INSTALL_PROMPT.md)

## Make it yours

Choose [how your agent talks](skills/omachine-ops/references/models-and-config.md#static-prompt-slots-zone-0c--zone-b0d), teach it a routine and connect the tools it needs to do the work.

<picture>
  <source media="(max-width: 620px)" srcset="docs/assets/home/customization-compact.svg">
  <img src="docs/assets/home/customization.svg" width="100%" alt="Shape your agent’s personality, save preferences in memory, teach it skills, connect tools through MCP, give it a workspace and schedule automations.">
</picture>

> Run the tests on my workstation. Only tell me which ones failed.

With [Workspace](extensions/workspace/) and [Scheduler](extensions/scheduler/) configured, the test run can wake your agent when it finishes. Teach it your [triage routine](skills/omachine-ops/references/embodied-and-skills.md#disambiguation-om-skill-vs-om-agent-skills) and connect your issue tracker over [MCP](skills/omachine-ops/references/extensions-and-mcp.md#mcp-extension-om-mcp) so it can flag known failures.

## Beyond the desktop

Give your agent a body. The [Embodied extension](extensions/embodied/) connects it to a world through a separate adapter. The adapter defines what the agent can see and do there.

<p align="center">
  <a href="https://github.com/EricSanchezok/o-machine-embodied/tree/main/bodies/minecraft"><picture>
    <source media="(max-width: 620px)" srcset="docs/assets/home/minecraft.svg" width="100%">
    <img src="docs/assets/home/minecraft.svg" width="48%" align="top" alt="Minecraft — Walk through a shared world, gather materials and build alongside a player.">
  </picture></a> &nbsp;&nbsp;
  <a href="https://github.com/EricSanchezok/o-machine-embodied/tree/main/bodies/libero-kitchen"><picture>
    <source media="(max-width: 620px)" srcset="docs/assets/home/libero-kitchen.svg" width="100%">
    <img src="docs/assets/home/libero-kitchen.svg" width="48%" align="top" alt="LIBERO Kitchen — See through two cameras and control a simulated robot arm in a kitchen.">
  </picture></a>
</p>

Have a different world in mind? Build an adapter with the [Python](https://github.com/EricSanchezok/o-machine-embodied/tree/main/sdks/python) or [TypeScript](https://github.com/EricSanchezok/o-machine-embodied/tree/main/sdks/typescript) SDK.

## Under the hood

The name comes from Alan Turing’s 1939 *oracle machine*. In O-Machine, a Rust kernel keeps a record of events and consults a language model to decide what to do next.

<picture>
  <source media="(max-width: 620px)" srcset="docs/assets/home/architecture-compact.svg">
  <img src="docs/assets/home/architecture.svg" width="100%" alt="Homie and the CLI connect to the Rust kernel, which schedules work, maintains history and communicates with models and extensions.">
</picture>

The server owns the agent’s state. Its foreground can work on several requests at once. If you change your mind, it can drop pending replies and combine the affected requests before sending anything.

[Architecture](docs/architecture.md) · [Concurrent execution](docs/decisions/0030-concurrent-foreground-trajectory-execution.md) · [Extensions](extensions/)

## Research

**When is it worth starting two tasks at once?** Planning both trips in parallel can save you time. If you change your mind halfway through, how much work goes to waste?

- [Live evaluations](evals/README.md) test scenarios like Tokyo and Rome with a real server and model.
- [Simulations](experiments/README.md) compare six scheduling strategies on the same workload, tracking latency, cost and discarded work.

To cite the software, use **Cite this repository** or [CITATION.cff](CITATION.cff).

## Community & license

What have you taught your agent? [Share an idea](https://github.com/EricSanchezok/o-machine/issues) or [contribute an extension](CONTRIBUTING.md).

[MPL-2.0 license](LICENSE)&nbsp; · &nbsp;<a href="https://www.sii.edu.cn/"><img src="docs/assets/home/sii.png" width="84" align="absmiddle" alt="上海创智学院 · Shanghai Innovation Institute"></a>
