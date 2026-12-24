# Draw bounded native figures from answer data

## Status

Accepted
Class: architecture

## Context and Problem Statement

A collection of unlabelled strokes can show a trajectory but gives little help with scale, direction and moving parts. A visual explanation must fit a phone, support dark themes and remain usable when the authoring extension disconnects. Existing clients understand a closed set of components.

## Decision Drivers

Support clear visual explanations without increasing execution authority, preserve historical answers, allow inspection without a round trip, and keep one geometry implementation for both readers.

## Considered Options

1. Deliver arbitrary SVG or a web surface to each reader.
2. Add a separate component per subject, such as a lever or orbit.
3. Project a bounded drawing vocabulary from typed data, then let each host paint shared geometry.

## Decision Outcome

Choose option 3. The optional extension validates a small numerical scene, including the number of shapes, points and transformations. Only the shared reader constructs paths. Hosts pick colors, type, touch targets and controls. Selection and enlargement are local viewing actions. Authored state changes continue through the existing control and calculation boundary.

Choose the oldest complete document format at composition time. New vocabulary uses a separately negotiated format. An older reader receives the accompanying text through the existing filtering mechanism. The transport envelope, stored choices, provider access and message routing remain unchanged.

## Pros and Cons of the Options

Raw markup is expressive but adds another parser and external resource policy. Subject-specific components make each new domain depend on both clients. Bounded geometry keeps the drawing portable and gives authors freedom to combine primitives. It costs a format transition and requires explicit limits. Exact layout and domain correctness still depend on the author.

## Links

- [Native illustrations](../specs/0063-native-illustrations.md)
- [Local interactive answers](0095-local-interactive-answers.md)
- [Delegation](0096-delegated-visual-answers.md)
