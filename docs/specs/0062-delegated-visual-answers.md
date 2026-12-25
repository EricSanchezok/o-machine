# Delegated visual answers

Artifact-Version: 1
Status: Implemented

## Intent

Let people ask ordinary questions. Make a short visual comparison, a trend or a local experiment available when seeing the relationship makes the answer clearer, including small questions. Keep one-off facts, plain text requests and client interactions lightweight. Preserve the [interactive answer boundary](0061-interactive-answers.md).

## Contract

The UI extension describes when to delegate in its discoverable capability claim and Skill summary. A permitted subject Bot owns both analysis and composition. Expose authoring tools to Bots, keep delivery in the existing message tools and require no permanent specialist. Register the embedded `visualize` Skill on the active extension session with explicit interface prerequisites. Losing the producer must not break an already delivered answer. Preserve the catalog and composition operations, existing arguments, the presentation reference, `om-ui-v1` and the independent text answer. Keep layout, bounded program and data validation outside the kernel. Small non-sensitive series may be authored as data without a program and must become ordinary content-addressed assets. Existing readers must retain a meaningful primary series.

Teach the agent to carry a correction to the responsible Bot, preserve unchanged requirements and supersede obsolete work. A cancellation ends the request. An unrelated question should not cancel it. Keep review of the current request and originating channel with Foreground. Do not grant automatic delivery authority or promise atomic retraction of an in-flight message. Keep local choices private and initial results useful without interaction. Design both native views for narrow layouts, light and dark modes and discoverable comparisons.

## Plan

Use the extension registration and existing Skill lifecycle, an additive authoring interface, shared native data projection and platform-specific rendering. Keep product prompts outside shared core. Exercise the packaged guide, examples, old documents and live delegation.

## Verification

Run extension unit and loopback tests, both clients' applicable suites and repository gates. Use isolated real-model requests without naming presentation mechanisms, including simple visuals, plain text controls, changing constraints, interruption and cancellation. Check the delivered references and resulting calculations. Open actual responses on an Android emulator and exercise the native controls and themes.

## Evidence

- [Skill examples](../../extensions/ui/tests/integration/guide.rs) run through composition, preparation and local interaction. [Authoring tests](../../extensions/ui/tests/integration/authoring.rs) cover file ordering, invalid inputs, selection and comparisons. [Document tests](../../extensions/ui/tests/unit/documents.rs) cover legacy series, diagnostics and untrusted inputs.
- [Client tests](../../apps/roamie/mobile/tests/unit/interactiveAnswers.test.ts) cover chart coordinates, layout, local choices and reconnects during an outstanding edit. Both client workspaces passed their Rust and frontend checks.
- Following the [verification procedure](../../extensions/ui/README.md#verify-delivery), 28 isolated DeepSeek Flash conversations produced visual answers in 19 of 20 comparison or explanation trials and none of eight text, narrowing or cancellation controls. All 20 delivered documents, including a revised answer, opened in the native interpreter. Two mid-task price changes each produced one corrected delivery. In one trial the model also sent two progress messages. Model behavior can vary between runs.
- A Pixel 8 Android emulator exercised real-model answers, selection, scrolling, expansion, reset, a corrected quote, saved choices, both themes and local interaction while disconnected. Homie's web components ran in a narrow browser surface with the Rust runtime and replayed the same documents. The desktop shell was not part of this check.
