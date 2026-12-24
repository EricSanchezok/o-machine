<p align="center">
  <img src="docs/assets/home/banner.svg" width="100%" alt="O-Machine — Your personal AI agent, yours to shape.">
</p>

<p align="center">
  <a href="#get-started"><strong>Get Started</strong></a> ·
  <a href="apps/homie/README.md">Homie</a> ·
  <a href="apps/roamie/mobile/README.md">Roamie</a> ·
  <a href="#one-agent-many-machines">Architecture</a> ·
  <a href="#make-it-yours">Extensions</a> ·
  <a href="https://arxiv.org/abs/2612.34304">Paper</a>
</p>

<picture>
  <source media="(max-width: 620px)" srcset="docs/assets/home/principles-compact.svg">
  <img src="docs/assets/home/principles.svg" width="100%" alt="Always Present — One agent remembers you across devices and keeps working while you’re away. Never Blocked — Keep talking while your agent works. One message can redirect several tasks at once. Distributed by Design — Run extensions on different machines. They all connect to the same agent.">
</picture>

## One agent, wherever you are

Meet [Homie](apps/homie/README.md) on your desktop. Take [Roamie](apps/roamie/mobile/README.md) with you. Or talk to the same agent from your [terminal](deploy/README.md#installing-the-client-cli-deployinstallsh).

<p align="center">
  <picture>
    <source media="(max-width: 620px)" srcset="docs/assets/home/companions-compact.svg">
    <img src="docs/assets/home/companions.svg" width="100%" alt="At 09:00 in Homie, you ask the Test Bot to run the test suite on the build server. At 09:15 on the train, you open the same Bot in Roamie and ask it to rerun just the two tests that failed.">
  </picture>
</p>

Close your laptop and catch the train. The tests keep running on the server. Open the same Bot in Roamie to check on the run or change the plan.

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

One agent works on two branches of the same conversation in the foreground. Your follow-up cancels both drafts. The agent reads all three messages together and writes a single reply.

[How it works](docs/decisions/0030-concurrent-foreground-trajectory-execution.md) · [Travel scenario](evals/src/om_eval/suites/concurrency.py#L203-L268)

</details>

## One agent, many machines

Each extension runs in its own process. You can keep everything on one computer or run each extension where it has access to the files, apps or hardware it needs.

<picture>
  <source media="(max-width: 620px)" srcset="docs/assets/home/architecture-compact.svg">
  <img src="docs/assets/home/architecture.svg" width="100%" alt="Homie, Roamie and the CLI reach one O-Machine kernel, which consults a language model. Extensions connect over om-ext/1. A Mac runs Browser and Workspace. A cloud server runs another Workspace, Scheduler, Memory, Speech and Push. A lab PC runs Embodied.">
</picture>

Here, [Workspace](extensions/workspace/) runs twice. Your agent can edit code on your Mac and run tests on the cloud server. Each machine keeps its own files.

[Multi-machine extensions](docs/development.md#multi-instance-and-node-bound-extension-design) · [Architecture](docs/architecture.md)

## Get started

On Linux or macOS with Docker Compose v2, run the setup wizard.

```sh
git clone https://github.com/EricSanchezok/o-machine.git
cd o-machine
./deploy/setup.sh
```

Download Homie for your desktop or the Roamie APK for Android from [Releases](https://github.com/EricSanchezok/o-machine/releases/latest), or [install the CLI](deploy/README.md#installing-the-client-cli-deployinstallsh). Pair your device and [choose a model](skills/omachine-ops/references/models-and-config.md#llm-providers--failover-routes).

[Deployment guide](deploy/README.md) · [Setup with a coding agent](INSTALL_PROMPT.md)

## Make it yours

Choose [how your agent talks](skills/omachine-ops/references/models-and-config.md#static-prompt-slots-zone-0c--zone-b0d), teach it your routines with [skills](skills/omachine-ops/references/embodied-and-skills.md#disambiguation-om-skill-vs-om-agent-skills) and give it new abilities with extensions.

<picture>
  <source media="(max-width: 620px)" srcset="docs/assets/home/customization-compact.svg">
  <img src="docs/assets/home/customization.svg" width="100%" alt="Remember with Memory, communicate with Speech and Push, organize with Todo and Scheduler, work with Browser and Workspace, connect with MCP and Realtime, and act through Embodied.">
</picture>

> Every Friday, check the libraries we use for breaking changes.

[Scheduler](extensions/scheduler/) starts the review. [Workspace](extensions/workspace/) reads your lockfile and [Browser](extensions/browser/) checks the release notes. Follow the Bot in Roamie to get [notifications](extensions/push/) on your phone.

[Browse extensions](extensions/) · [Build your own](docs/development.md#extension-authoring--ecosystem-invariants) · [Rust SDK](crates/sdk/src/ext/)

## Give your agent a body

The [Embodied extension](extensions/embodied/) connects your agent to games and simulators. Each adapter defines what the agent can see and do in its world.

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

O-Machine takes its name from Alan Turing’s 1939 *oracle machine*. A Rust kernel keeps the agent’s history, schedules work, and consults a language model to decide what to do next.

Local and remote extensions connect to the kernel over the same protocol, `om-ext/1`. An extension you write can register tools, supply context before the model replies, or notify the agent when a job finishes.

[Extension protocol](docs/decisions/0008-extension-plane-and-hot-plug-architecture.md) · [Concurrent execution](docs/decisions/0030-concurrent-foreground-trajectory-execution.md) · [Design decisions](docs/decisions/)

## Research

**[O-Machine: Asynchronous Agent Harnesses for Persistent Intelligence](https://arxiv.org/abs/2612.34304)** · *arXiv:2612.34304* · [PDF](docs/paper/o-machine.pdf)<br>Xiaohang Nie, Zhengxi Yu, Youling Xiang, Zihan Guo, Hanwen Zhu, Yuanjian Zhou, and Weinan Zhang

**When is it worth starting two tasks at once?** Planning both trips in parallel saves time if you want both itineraries. How much work goes to waste if you change your mind?

- [Live evaluations](evals/README.md) test scenarios like Tokyo and Rome with a real server and model.
- [Simulations](experiments/README.md) compare six scheduling strategies on the same workload, tracking latency, cost and discarded work.

Use **Cite this repository** to cite the paper. [CITATION.cff](CITATION.cff) also includes the software citation.

<details>
<summary>BibTeX</summary>

```bibtex
@misc{nie2026omachine,
  title         = {{O-Machine}: Asynchronous Agent Harnesses for Persistent Intelligence},
  author        = {Nie, Xiaohang and Yu, Zhengxi and Xiang, Youling and Guo, Zihan and
                   Zhu, Hanwen and Zhou, Yuanjian and Zhang, Weinan},
  year          = {2026},
  eprint        = {2612.34304},
  archivePrefix = {arXiv},
  primaryClass  = {cs.AI},
  doi           = {10.48550/arXiv.2612.34304},
  url           = {https://arxiv.org/abs/2612.34304}
}
```

</details>

## Community & license

What have you taught your agent? [Share an idea](https://github.com/EricSanchezok/o-machine/issues) or [contribute an extension](CONTRIBUTING.md).

[MPL-2.0 license](LICENSE)&nbsp; · &nbsp;<a href="https://www.sii.edu.cn/"><img src="docs/assets/home/sii.png" width="84" align="absmiddle" alt="上海创智学院 · Shanghai Innovation Institute"></a>
