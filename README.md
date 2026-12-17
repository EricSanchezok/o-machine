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

## A change of plans

While O-Machine plans two trips in parallel, you change your mind.

<p align="center">
  <img src="docs/assets/home/trips.svg" width="100%" alt="Plan five days in Tokyo. And five days in Rome. Actually, skip both itineraries. Compare fall weather and prices in three bullets.">
</p>

<p align="center">
  <img src="docs/assets/o-machine-icon.png" width="48" align="middle" alt=""> &nbsp;
  <strong>You get just the comparison.</strong>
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

Follow the pairing instructions to connect [Homie](apps/homie/README.md) or the [CLI](deploy/README.md#installing-the-client-cli-deployinstallsh). [Choose a model](skills/omachine-ops/references/models-and-config.md#llm-providers--failover-routes) and start chatting.

[Deployment guide](deploy/README.md) · [Setup with a coding agent](INSTALL_PROMPT.md)

## Make it yours

> Run the tests on my workstation. Only tell me which ones failed.

<p align="center">
  <img src="docs/assets/home/workflow.svg" width="680" alt="Workspace runs the tests. Scheduler watches for completion. O-Machine reports only the failures.">
</p>

With [Workspace and Scheduler](deploy/README.md#installing--upgrading-extensions-at-runtime) configured, a test run can wake your agent when it finishes. Choose [your agent’s tone](skills/omachine-ops/references/models-and-config.md#static-prompt-slots-zone-0c--zone-b0d), teach it [your workflow](skills/omachine-ops/references/embodied-and-skills.md#disambiguation-om-skill-vs-om-agent-skills), and [connect your tools](skills/omachine-ops/references/extensions-and-mcp.md#mcp-extension-om-mcp).

## Architecture and research

Explore the [Rust kernel](docs/architecture.md), run [live evaluations](evals/README.md), or compare scheduling policies in [simulations](experiments/README.md).

---

<p align="center">
  <a href="https://www.sii.edu.cn/"><img src="docs/assets/home/sii.png" width="178" alt="上海创智学院 · Shanghai Innovation Institute"></a>
</p>
