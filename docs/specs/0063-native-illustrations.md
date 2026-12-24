# Native illustrations in conversational answers

Artifact-Version: 1
Status: Implemented

## Intent

A reader should see the relationship that answers their question before seeing a set of controls. Let the subject Bot illustrate a mechanism, show a comparison or vary an assumption without asking the reader for presentation instructions. Preserve the [delegation contract](0062-delegated-visual-answers.md) and [local execution boundary](0061-interactive-answers.md).

## Contract

- Extend the authoring vocabulary additively. Preserve existing components and choose the oldest format that can represent the complete answer. Use the existing presentation envelope, negotiated format filtering and standalone text fallback. Old readers must never receive an incomplete illustration.
- Accept bounded, typed geometry and plain text from fixed data or local calculations. Allow semantic colors, annotations, transforms and local inspection. Reject arbitrary markup, links, commands, client styles, non-finite geometry and excessive work. Provide a labeled alternative. A calculation cannot add an action or create a new control.
- Keep the form of the drawing and the validation rules in the optional UI extension. Share geometry, reading order and layout policy between clients. Each host owns theme, hit targets, disclosure, accessible controls and expanded reading. Reading a figure or opening a detail must not mutate saved choices, start a model turn, create a draft or perform a service operation.
- Give one result or illustration visual priority. Group short choices, collapse long lists, reserve business buttons for intentional actions and keep initial values legible. Only a change from the initial controls or calculation memory reveals a localized reset icon. Reset must keep the layout stable, restore the initial result and avoid network work. Retain existing confirmation and session protections.
- Teach authors to separate a durable textual conclusion from changing figures, use meaningful labels and units, remove repetition and keep secondary evidence optional. Existing correction, cancellation and privacy instructions remain in force.

## Plan

Extend the UI compiler and projection, add the shared figure and layout logic, implement both host views and update the discoverable guide and runnable examples. Use a disposable OMS and synthetic questions for delivery checks. No gateway, kernel, protocol or account changes.

## Verification

Cover format selection, malformed and oversized inputs, initial memory, observed interaction, old paths, chart marks, narrow layouts, disclosure and direct inspection. Run extension, workspace and client suites. Ask a real model natural questions including a mechanism, a comparison and a text control. Check delivered documents, actual values and visual results on Android and Homie, including themes and reset.

## Evidence

- [Drawing tests](../../extensions/ui/tests/unit/drawings.rs) cover format selection, invalid and excessive geometry, linked choices and the initial calculation memory. [Composition tests](../../extensions/ui/tests/integration/authoring.rs) and the [guide examples](../../extensions/ui/tests/integration/guide.rs) exercise the authoring path. Readers that advertised both formats, either format or neither received the same fallback text and only matching references in an isolated nine-message replay.
- [Reader tests](../../apps/roamie/mobile/tests/unit/interactiveAnswers.test.ts) cover chart layout, transformed hit regions, dimensions near the canvas edge, local inspection and expanded actions. Both client workspaces passed their Rust and frontend checks. In a Chromium harness, Homie's components kept the plot stationary across 81 inspected points on six answers. The desktop shell was outside this check.
- Following the [delivery procedure](../../extensions/ui/README.md#verify-delivery), isolated DeepSeek Flash sessions received ordinary questions without presentation requests. A ladder, gears and a seesaw produced drawings, two measured trends retained the original samples and a time calculation stayed in text. In two trials with a mid-task price correction only the revised answer was delivered. Model choices varied. One early trial timed out and another added an estimated crossing, prompting explicit guidance to keep observations separate.
- The real-model documents ran through 154 local input changes across nine answers, checking calculations and restoration of the starting view. A Pixel 8 emulator exercised Roamie's release build with real delivery and replay, both themes, enlarged text, selection, zoom, pan, restoration and disconnection. A nine-point fare comparison kept the same axis bounds throughout touch inspection. Already open calculations remained usable offline. A cold start without connectivity showed the text until reconnection.
