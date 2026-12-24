# Interactive answers

Artifact-Version: 1
Status: Implemented

## Intent

A human or agent can receive a complete answer with optional local interaction. Keep the [message contract](0055-message-presentations.md), speaking policy, resource retention and channel isolation intact. Support Homie and Roamie without requiring an active producer, another model, a browser page or a stream of partial answers.

## Contract

### Authoring and delivery

The optional UI extension offers a discoverable catalog and a compose tool to permitted agents. Composition compiles a constrained component layout and verifies resource declarations. It creates a temporary versioned presentation and returns its reference. It cannot publish messages, perform business actions or run the authored program. A validated reference travels with a self-contained text answer through the existing message tools. Recipients opt in per connection. Preserve attachments, reply attribution, old readers and text fallback on every failure.

Use existing content-addressed resources for data, images and programs. Only manifest assets are eligible for loading. Enforce bounded bytes, decoded sizes and structure before display. Treat every producer as untrusted. No implicit files, resource discovery, URLs, tokens, credentials, external modules, raw markup in a host view or private data copied into shared tool arguments. A digest provides integrity, not authorization. Only explicit message attachments enter the conversation library.

### Local execution

Use one component vocabulary for static, built-in and programmable views. Render through each application's native component system, with accessible controls, light and dark themes, English and Simplified Chinese host strings. The host owns gestures, scrolling, editing, navigation and confirmation. Rendering or refreshing a view cannot send a message or mutate a service.

Run bounded synchronous JavaScript only in a separate interpreter with no host APIs, on a worker with memory, stack, time, concurrency and result limits. Provide only scoped JSON inputs and accept validated presentation values. Do not run scripts in the application JavaScript context. Fail closed on malformed, missing or mismatched resources and on execution errors. Keep the message readable and allow recovery. Scope local choices to the active machine, conversation, event and document. Avoid background execution and discard stale results. Never transfer private edits by forwarding the same reference.

### User intent

Continue through an editable message draft. Bind business operations to a closed set of typed intents. Resolve an authorized business service, show the real object and action in trusted host chrome, require explicit confirmation, enforce its expected revision and never replay a mutation automatically. Refuse missing services, stale identities and stale revisions.

## Plan

Share the document and client runtime under the UI extension with separate host and client builds. Integrate negotiation and message handling in both application workspaces. Exercise production delivery on a disposable machine.

## Verification

Exercise validation, isolation budgets, computation, local state recovery, duplicate delivery, denied actions and real content-addressed transfers. Test text-only and capable readers, direct and Bot delivery, both application renderers, an Android emulator, network loss, an actual model, and the existing Rust and UI gates.

## Evidence

- [Metered calculations](../decisions/0099-metered-answer-calculations.md) enforce the same limits during compilation, built-ins and serialization. [Boundary regressions](../postmortems/0014-answer-execution-boundary.md#guardrails) cover producer rejection and reader recovery. [Shared asset tests](../../extensions/ui/tests/unit/assets.rs) exercise the additive v3 format, duplicate names for one file, invalid aliases and the encoded preview budget.
- A Chromium component run with simulated Homie IPC exercised dropdowns above a zoomed answer, decimal steps, reset and a changed session. Android 8 and 16 emulators ran the Roamie components with a test bridge. Both restored a focused draft on a single reset despite a double tap, blocked failed edits and reloaded the authoritative revision after reconnect.
- [Document and calculation tests](../../extensions/ui/tests/unit/main.rs) cover strict composition, resource identity, conditional layout, native projections, computation budgets and recovery.
- [Transfer and replay tests](../../extensions/ui/tests/integration/main.rs) exercise SDK storage, reuse after disconnect, stale revisions and missing assets.
- [Task reviews](../../extensions/todo/tests/integration/completion.rs) verify provider resolution, current item details and conditional completion.
- [Homie](../../apps/homie/core/tests/integration/interactive_answers.rs) and [Roamie](../../apps/roamie/core/tests/integration/runtime/answers.rs) exercise real gateway sessions, message identity and local choice lifetimes. [Interaction tests](../../apps/roamie/mobile/tests/unit/interactiveAnswers.test.ts) cover ordering, recovery and shared layout.
- A disposable OMS with DeepSeek Flash produced a calculator, a comparison chart and a Bot message backed by a JSON file. An Android emulator exercised weak connectivity, offline changes, drafts and task confirmation. A Tauri panel exercised the native Homie bridge, local price changes, draft and reset. A browser running the panel with the Rust runtime also exercised the same Bot table. See the [verification procedure](../../extensions/ui/README.md#verify-delivery).
