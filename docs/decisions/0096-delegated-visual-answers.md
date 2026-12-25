# Delegate visual answers to the Bot doing the work

## Status

Accepted
Class: architecture

## Context and Problem Statement

A useful answer may be a single visual comparison or a longer investigation with several editable assumptions. The person asking often knows which decision matters without knowing which representation will help. Composing and repairing the visual requires the same facts and constraints as the analysis.

## Decision Drivers

Preserve channel ownership and responsiveness, minimize repeated context, allow a correction during analysis and keep client interactions independent of the model.

## Considered Options

1. Teach every Foreground session the complete authoring grammar.
2. Forward every analysis through a separate visualization specialist.
3. Advertise the decision to delegate and give the subject Bot an on-demand guide and authoring tools.

## Decision Outcome

Choose option 3. The optional extension owns discovery, the Skill, authoring and diagnostics. Foreground selects or updates a Bot and checks the final report against the requesting conversation. The Bot supplies a standalone answer with an immutable reference. Recipients retain the [native rendering boundary](0095-local-interactive-answers.md). The extension does not own a second task registry, message router or execution environment on the server.

## Pros and Cons of the Options

Direct authoring can save a handoff for small answers but keeps grammar and repair traffic in the conversation. A permanent specialist can concentrate design knowledge but adds a second handoff and a second place to reconcile corrections. Delegating to the subject Bot confines authoring to the context with the facts and preserves ordinary text replies. It costs a handoff and relies on the agents to honor updates. Historical messages cannot be recalled by the extension.

## Links

- [Delegated visual answers](../specs/0062-delegated-visual-answers.md)
- [Local interactive answers](0095-local-interactive-answers.md)
- [Capability and prompt assembly](0022-dynamic-capability-linking-and-surface-driven-prompts.md)
- [Agent-facing tools](0023-agent-native-tool-surface-and-output-projections.md)
