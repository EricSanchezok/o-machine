# Composition and native calculation limits shared an unsafe assumption

Artifact-Version: 1

## Executive summary

The answer composer could evaluate authored JavaScript during a syntax check. On clients, some built-ins could outlast the calculation deadline and hold other requests behind them. Composition now checks a single function without running it, and clients meter the interpreter itself. The review found no evidence of native code execution or access to application data.

## Summary

The producer needed only a syntax verdict. Its previous construction evaluated a script containing untrusted source. The client relied on periodic interpreter callbacks and a shared write permit, so the worst-case delay could also affect independent messages.

## Timeline

The first implementation tested ordinary calculations, malformed syntax and JavaScript loops. Pre-release review identified a missing structural check at the producer and budget gaps during built-in operations. Focused tests verified rejection at composition, bounded failure on the reader and continued use of the next answer.

## Root cause

The tests assumed that the parser would always treat the supplied text as the body of one function and that all expensive work would encounter a JavaScript interrupt. Neither was a property of the underlying API. A timeout around an asynchronous wait would have left running work behind.

## Guardrails

- [Composition tests](../../extensions/ui/tests/integration/authoring.rs) cover structural rejection, useful locations without private source text and failure before uploads.
- [Calculation tests](../../extensions/ui/tests/unit/calculations.rs) exercise the pinned interpreter, bounded built-ins, synchronous results and recovery.
- [Transfer and transition tests](../../extensions/ui/tests/integration/main.rs) exercise independent occurrences and stale revisions. [Reader tests](../../apps/roamie/mobile/tests/unit/interactiveAnswers.test.ts) check recovery without replaying uncertain edits.
- [ADR 0099](../decisions/0099-metered-answer-calculations.md) records the complete execution boundary and upgrade obligations.
