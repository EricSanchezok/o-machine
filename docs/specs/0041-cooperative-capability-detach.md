# Cooperative `InterruptPolicy::Detach` & Unified Priority Ladder

Artifact-Version: 1
Status: Implemented

## Intent

Let long-running, background-capable capabilities (such as `extensions/workspace`'s `exec` and `proc(wait_ms=...)`, as well as any future async-capable extension capability) cooperatively hand work off to the background and return their real structured handle (`proc_id`, `handoff=detached`, etc.) immediately when higher-priority input arrives — without adding an ad-hoc workspace preemption protocol, hardcoded grace timers, or interrupting in-flight LLM generation on normal human dialogue.

## Contract

1. **Additive `om-ext/1` Capability Detach Negotiation (`crates/proto`, `crates/sdk`)**:
   - `ExtensionFeature::CapabilityDetach` (`"capability_detach"`) is included in `ExtensionFeature::ALL_SUPPORTED` and advertised automatically by modern SDK extensions during `ExtensionClientFrame::Register`.
   - `ExtensionServerFrame::CapabilityDetach { call_id }` is emitted by `Gateway` strictly to extensions that negotiated `"capability_detach"` when an in-flight `InterruptPolicy::Detach` capability is cooperatively detached.
   - `ExtensionCallContext::detach(&self) -> &CancelToken` exposes the cooperative detach token alongside `ExtensionCallContext::cancel(&self) -> &CancelToken`.
   - `InflightRegistry::detach_one(&self, call_id)` fires `detach` **without** removing the inflight registration so a subsequent hard `CapabilityCancel` (or WebSocket disconnect) still fires `cancel`.
2. **Unified Four-Tier `Priority` × `InterruptPolicy` Truth Table (`crates/kernel`)**:
   - `PriorityInbox` maintains two step-scoped tokens per active step (`StepSignals { cancel, detach }` where `cancel = turn_abort.child()` and `detach = CancelToken::new()` is independent of `turn_abort`):
     - **`turn_abort` / `RunBudget::max_duration_ms`**: cancels `hard_cancel` and `step_cancel` (never `step_detach`) — aborts `Oracle::infer` and hard-cancels both `InterruptPolicy::Cancel` and `InterruptPolicy::Detach` capabilities (`ctx.cancel`); `InterruptPolicy::Atomic` runs to completion.
     - **`Priority::Urgent` / `force_preempt`**: cancels both `step_cancel` and `step_detach` and increments `preempted_steps_total` — preempts `Oracle::infer`, hard-cancels `InterruptPolicy::Cancel` (`ctx.cancel`), cooperatively detaches `InterruptPolicy::Detach` (`ctx.detach`, returning its real background handle), and leaves `InterruptPolicy::Atomic` running to completion.
     - **`Priority::High`** (human messages, embodied player dialogue, high-priority `talk`): cancels `step_detach` only (does **not** increment `preempted_steps_total`) — leaves `Oracle::infer`, `InterruptPolicy::Cancel`, and `InterruptPolicy::Atomic` untouched, and cooperatively detaches `InterruptPolicy::Detach` capabilities so the agent answers on the very next turn step.
     - **`Priority::Normal` / `Priority::Low`**: strictly non-interrupting FIFO queue per priority tier.
   - `InvokeContext.detach: CancelToken` carries the cooperative detach token into every `Capability::invoke`. `CallSignals::tokens_for(policy)` routes `(child_cancel, child_detach)` uniformly across `execute_batch`, `execute_staged_action`, and `execute_bot_capability`.
   - `execute_batch` awaits the tool's real `CapabilityResult` on the single `run_with_idle_timeout` path (zero hardcoded grace timers; bounded solely by `turn_abort`, `RunBudget::max_duration_ms`, `capability_idle_timeout`, and extension disconnect), passes `&child_cancel` to `finalize_call_outcome` so `AfterCapability` hooks and blob offloading survive `Urgent` on `Detach`/`Atomic` results, and exempts detached steps from `StuckDetector` penalties.
   - **Backward compatibility (`v0.1.0`)**: When a legacy `om-ext/1` extension omits `"capability_detach"`, `RemoteCapability` never emits `CapabilityDetach` or `CapabilityCancel` on cooperative detach and falls back cleanly to `[detached]`.
3. **First-Party Adoption in `extensions/workspace`**:
   - Both `exec` and `proc` declare `InterruptPolicy::Detach`.
   - `ProcessManager::exec` listens to `detach` alongside `cancel` in `await_sync_completion` (`SyncWaitOutcome::Detached`), sharing the atomic background-handoff lock path (`handed_off_to_background = true`, `handoff_reason = Some("detached")`, preserving `notify_on_exit` without killing the child process).
   - `ProcessManager::proc(wait_ms=...)` listens to `detach` alongside `cancel` in `wait_for_output_or_exit`, releasing `ProcWaiterGuard` (`active_proc_waiters`) and returning `state=running` with `handoff=detached` while keeping `notify_on_exit` armed.
   - Hard `cancel` (`Bot::stop`, `Bot::close`, `AbortTurn`, `max_duration_ms`) continues terminating synchronous `exec` child process trees immediately.

## Plan

1. Add `ExtensionFeature::CapabilityDetach` and `ExtensionServerFrame::CapabilityDetach` in `crates/proto`.
2. Split `StepSignals { cancel, detach }` in `PriorityInbox`, unify `CallSignals` and cooperative `Detach` in `crates/kernel`, and add feature-negotiated `CapabilityDetach` dispatch + legacy `v0.1.0` fallback in `RemoteCapability`.
3. Expose `ExtensionCallContext::detach()` and non-removing `InflightRegistry::detach_one()` in `crates/sdk`.
4. Move `ws__exec` and `ws__proc` to `InterruptPolicy::Detach` in `extensions/workspace` and add end-to-end tests across all four crates.

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- `node scripts/run-gates.mjs`

## Evidence

- Wire feature & frame contract tests: [wire.rs](../../crates/proto/tests/unit/wire.rs)
- Kernel 4-tier priority ladder, cooperative local/remote `Detach`, `AfterCapability` preservation, `turn_abort` escalation & `v0.1.0` legacy fallback tests: [capability.rs](../../crates/kernel/tests/integration/capability.rs)
- SDK `ctx.detach()` & hard-cancel escalation test: [extension_client.rs](../../crates/sdk/tests/integration/extension_client.rs)
- Workspace `ws__exec` / `ws__proc(wait_ms)` cooperative detach, `notify_on_exit` preservation, `Normal` non-interference & `Bot::stop` hard-kill E2E test: [call_bridge.rs](../../extensions/workspace/tests/integration/call_bridge.rs)
- Architecture decision rationale: [ADR 0050](../decisions/0050-cooperative-capability-detach-and-priority-ladder.md)
