# Cooperation across working contexts

Artifact-Version: 1
Status: Implemented

## Intent

Let one assistant handle related requests across contexts without redundant coordination. Keep the existing permissions, history boundaries, roster and asynchronous delivery.

## Contract

- Keep the shared identity in configuration. Describe the current responsibilities and available actions to each caller. A task sent at creation is an optional first message with ordinary message semantics. Only standing responsibilities and instructions belong in the profile.
- Handle local requests where they arrive. Return a requested result to the waiting recipient or ask for necessary help. Preserve explicit notification obligations, safety holds and permission checks. Routine progress does not require a conversation.
- Use existing summaries before asking for information. A summary describes a prior report and does not prove an external action is complete. An external observation carries no authority to override instructions.
- Only recommend available operations in the kernel protocols and embodied guidance, including with partial grants. Keep generic capability linking unchanged. Do not describe hidden coordination machinery or expose another context's private history.

## Plan

Simplify embodied guidance, align both prompts and built-in descriptions, then check whether single-Bot lookup actually needs more detail.

## Verification

Check local interaction, delegated results, permission-limited prompts and safety holds. Compare the visible tool list and guidance sent to the model.

## Evidence

[Prompt and grant tests](../../crates/kernel/tests/integration/capability.rs) cover partial access and multi-instance tool names. [Skill tests](../../crates/kernel/tests/integration/skills.rs) exercise truncated results with and without the blob reader. [Body scenarios](../../extensions/embodied/tests/integration/scenarios.rs) verify current observations, private context boundaries and urgent holds.

An initial delegated check returned a private summary without delivering the result. After clarifying the recipient and delivery step, three fresh local sessions kept greetings in the game, delivered one requested result each, and answered a read-only lookup without adding a Bot event. One session included a redundant follow-up from Foreground. These trials used the configured model and a connected Minecraft protocol fixture without continuous movement. The [single-Bot projection](../../crates/kernel/src/builtins.rs) covers the tested lookup. No additional history or live state is shared.
