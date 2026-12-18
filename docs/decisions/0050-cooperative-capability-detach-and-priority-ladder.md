# Cooperative `InterruptPolicy::Detach` and Unified Four-Tier Priority Ladder

## Status

Accepted
Class: architecture

## Context and Problem Statement

When a specialist `Bot` (or `Foreground`) runs a long-horizon, background-capable capability such as `extensions/workspace`'s `exec(yield_ms=60000)` or `proc(wait_ms=60000)`, incoming human dialogue (delivered at `Priority::High` per [ADR 0038](0038-embodied-whisper-isolation-and-dialogue-watermark-guard.md)) previously had to wait until the full synchronous wait window expired.

At the same time, `InterruptPolicy::Detach` in `crates/kernel` was previously implemented as a passive kernel-side future drop (`caller_cancel.run_until_cancelled(...)` returning a synthetic `[detached]` error without sending any frame to the extension). Because the extension was never notified and never returned its structured handle (such as `proc_id`), the agent lost visibility into its still-running background job and could not track, inspect, or kill it cleanly.

We needed a domain-agnostic mechanism that lets background-capable tools hand work off cleanly on incoming high-priority messages without introducing workspace-specific kernel special cases, hardcoded grace timers, or fragmented preemption rules.

## Decision Drivers

- **Single-track microkernel generality**: Keep `crates/kernel` 100% domain-agnostic — zero workspace-specific frames, flags, or special cases.
- **No split-brain handles or magic timers**: Detached capabilities must return their real `CapabilityOutput` (including `proc_id` and `handoff=detached`) through the single normal result pipeline (`AfterCapability` hooks, blob offloading, 1:1 `call_id` pairing), without hardcoded grace windows (e.g., 300 ms) that race under WAN latency or load.
- **Preserve `Priority::High` non-interference with LLM streaming & `Cancel`/`Atomic` tools**: Per [ADR 0038](0038-embodied-whisper-isolation-and-dialogue-watermark-guard.md), ordinary human/player messages (`Priority::High`) must not abort in-flight `Oracle::infer` generation or hard-cancel non-detachable tools.
- **Zero self-interruption thrashing**: Background exit notifications (`notify_on_exit`), routine `talk`, and scheduled tasks (`Priority::Normal` / `Priority::Low`) must never detach an active tool wait.
- **Strict `v0.1.0+` wire compatibility**: Extensions speaking `om-ext/1` without advertising the new additive feature must never receive an unknown server frame.

## Considered Options

1. **Cooperative `InterruptPolicy::Detach` (`ctx.detach` + additive `om-ext/1` `CapabilityDetach` frame) with unified 4-tier `Priority` ladder (`High` -> `Detach` only)**
2. **Workspace-specific `soft_yield` preemption protocol alongside `InterruptPolicy`**
3. **Hardcoded short grace timer (e.g. 300 ms) in `executor.rs` before dropping `Detach` futures**
4. **Shrinking `yield_ms` / `wait_ms` ceilings globally without cooperative detach**
5. **Direct extension subscription to Bot inbox notifications**

## Decision Outcome

Chosen option: **Option 1 — Cooperative `InterruptPolicy::Detach` with unified 4-tier `Priority` ladder**, implemented in [Spec 0041](../specs/0041-cooperative-capability-detach.md).

- **Additive protocol & SDK entry point**: Added `ExtensionFeature::CapabilityDetach` (`"capability_detach"`) and `ExtensionServerFrame::CapabilityDetach { call_id }` to `crates/proto`, mirrored by `InvokeContext.detach: CancelToken` in `crates/kernel` and `ExtensionCallContext::detach()` in `crates/sdk`. `InflightRegistry::detach_one` fires `detach` without deregistering `call_id`, so a subsequent `CapabilityCancel` (from `turn_abort` or budget expiry) still escalates to hard cancellation cleanly.
- **Single 4-tier `Priority` × `InterruptPolicy` truth table**:
  - `turn_abort` / `RunBudget::max_duration_ms` -> hard-cancels `Oracle::infer`, `Cancel`, and `Detach` (`ctx.cancel`); `Atomic` runs to completion.
  - `Priority::Urgent` / `force_preempt` -> preempts `Oracle::infer`, hard-cancels `Cancel` (`ctx.cancel`), cooperatively detaches `Detach` (`ctx.detach`), leaves `Atomic` running to completion.
  - `Priority::High` -> leaves `Oracle::infer`, `Cancel`, and `Atomic` untouched; triggers **only** `ctx.detach` on `InterruptPolicy::Detach` (without bumping `preempted_steps_total`).
  - `Priority::Normal` / `Priority::Low` -> strictly non-interrupting FIFO queue per priority tier.
- **Single result path & legacy fallback**: Deleted the passive silent-drop `Detach` hack (`detached_outcome`) from `crates/kernel/src/capability/executor.rs`. Every `InterruptPolicy::Detach` invocation awaits its real `CapabilityResult` on the existing `run_with_idle_timeout` + `ctx.cancel` path (zero hardcoded grace timers). Only `RemoteCapability` retains a minimal `v0.1.0` compatibility branch returning `[detached]` when a legacy peer did not negotiate `"capability_detach"`.
- **First-party workspace adoption**: Moved `ws__exec` and `ws__proc` to `InterruptPolicy::Detach`, routing `ctx.detach()` directly into `ProcessManager`'s existing background-handoff (`SyncWaitOutcome::Detached`, `handoff=detached`, `notify_on_exit` preserved) and `ProcWaiterGuard` release paths while keeping `Bot::stop` / `turn_abort` hard-killing synchronous child process trees.

## Pros and Cons of the Options

### Option 1: Cooperative `InterruptPolicy::Detach` + unified 4-tier `Priority` ladder

- **Good**: Reuses existing `Priority` and `InterruptPolicy` concepts into one complete truth table with zero redundant protocols.
- **Good**: Zero hardcoded grace windows; returns authentic `proc_id` / `handoff=detached` results through `AfterCapability` and blob offloading.
- **Good**: Any future async extension capability (CI runners, browser waits, embodied tasks) gets cooperative yield simply by declaring `InterruptPolicy::Detach` and selecting on `ctx.detach()`.
- **Bad**: Under `Priority::Urgent`, a `ws__exec` command now hands off to background rather than being killed immediately (acceptable because explicit `stop` / `close` / `AbortTurn` / `ws__proc(kill=true)` still hard-kills the process tree, and preserving background work avoids accidental work loss on urgent conversational pivots).

### Option 2: Workspace-specific `soft_yield` preemption protocol

- **Good**: Leaves `InterruptPolicy::Detach` untouched.
- **Bad**: Creates two overlapping preemption mechanisms with conflicting semantics and leaks workspace assumptions into `crates/kernel`.

### Option 3: Hardcoded 300 ms grace timer in `executor.rs`

- **Good**: Bounds waiting if a buggy tool ignores `ctx.detach()`.
- **Bad**: Causes split-brain over WAN or CPU spikes: the kernel drops the real `CapabilityResult` carrying `proc_id` right before it arrives, stranding the live background process. Existing `turn_abort`, `RunBudget::max_duration_ms`, `capability_idle_timeout`, and disconnect detection already bound misbehaving tools cleanly.

### Option 4: Only shrinking `yield_ms` / `wait_ms` ceilings

- **Good**: Minimal code change.
- **Bad**: Forces every batch command to churn unnecessary LLM polling turns while still leaving multi-second unresponsive stalls during interactive chat.

### Option 5: Direct extension subscription to Bot inbox notifications

- **Good**: Requires no new `om-ext/1` upcall frame.
- **Bad**: Violates least-privilege isolation (exposing Bot message traffic to unrelated execution sidecars) and duplicates kernel priority scheduling rules inside extensions.

## Links

- [Spec 0041 — Cooperative `InterruptPolicy::Detach` & Unified Priority Ladder](../specs/0041-cooperative-capability-detach.md)
- [ADR 0005 — Unified `run_turn` runtime, three-timeline isolation, and stateful `Bot` architecture](0005-unified-runtime-and-bot-architecture.md)
- [ADR 0009 — Standalone `extensions/workspace` execution extension](0009-workspace-extension-architecture.md)
- [ADR 0038 — Embodied whisper channel framing and single-watermark pre-commit dialogue guard](0038-embodied-whisper-isolation-and-dialogue-watermark-guard.md)
- [ADR 0046 — CLI-First Capability Bridge (`om-call`), Group Prerequisites & Standalone-CLI Boundary](0046-cli-first-capability-bridge-and-group-prerequisites.md)
