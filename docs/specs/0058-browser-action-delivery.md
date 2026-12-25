# Browser action delivery

Artifact-Version: 1
Status: Implemented

## Intent

A Bot should be able to follow a link, observe where it landed and continue without guessing whether to click again. One request can contain several operations. The caller needs to know which ran even when the page moves, the backend fails or a follow-up read is unavailable.

## Contract

- Preserve the [Browser extension](0017-browser-extension.md) tool names, request fields, Control Plane and stored data. Keep tab ownership, handoff and live origin checks in the session manager. Only the backend adapter knows how to encode a browser action for PinchTab.
- Accept exactly one target for an element click. Dispatch at most once per requested click, including inside a sequence and during operator input. Never replay via a transport redirect, a second activation mechanism or an inferred replacement element. Do not infer transaction success from a dispatched click, a navigation or a timeout. Page scripts and independent requests are outside this guarantee.
- Preflight the sequence before causing effects. Execute in order on the addressed tab under its instance lock. Recheck ownership and pause state after acquiring the lock. Stop on a failed or uncertain step. Report progress, distinguish observation from dispatch, and guide the caller to inspect the current page before deciding what remains. An unavailable optional snapshot must preserve the completed actions.
- Allow observation after navigation. A later operation must not silently act on the previous page's stale references. Wait for requested page evidence using bounded, cancelable reads. Avoid assigning unrelated tabs to the caller when observation fails.
- A `wait` without a condition pauses for `ms` (default 500). With one rendered selector, visible text or literal URL substring, `ms` is the time budget (default 15000). Cap waits at 30000 ms. An unmet condition stops the sequence with `wait_timeout`. Waiting leaves the current snapshot refs untouched.
- Successful steps return their zero-based index, operation and acknowledgment. Include refreshed tab summaries for a changed destination or a new popup. Append a requested interactive or diff snapshot as raw bounded text after the receipt. Report an unavailable follow-up as a warning. An error identifies the first incomplete step and the completed prefix. A preflight error means no step ran.
- A blocked snapshot refreshes the owning tab's location from the tab list so the caller can resolve a dialog at the observed destination. Immediately before accepting or dismissing a dialog, check the fresh browser tab list again. An intervening navigation, a missing or ambiguous tab, or an unavailable list stops input even within the same batch. On cancellation, report the first incomplete step and distinguish input in progress from a step that never started. Allow up to two seconds to finish checking for new tabs after cancellation.
- Preserve default restrictions on evaluation, private hosts, profiles and secrets. Treat page and backend text as untrusted. Keep credentials, backend response bodies and internal endpoints out of action errors.

## Plan

Exercise a fixed version of PinchTab with a fresh Chrome profile and local pages. Compare page events and HTTP requests with the reported step outcomes. Consolidate execution in the Browser extension. Retain the distinction between explicit double clicks and ordinary activation.

## Verification

Use a deterministic backend for failed or incomplete responses, cancellation, concurrent handoff, popup attribution and post-action observation. Use live headless Chrome for navigation by snapshot ref and selector, a same-document transition, a slow action, an unrelated destination control, condition waits and the existing credential, upload and handoff workflow. Verify tool descriptions and the wire response through the extension gateway.

## Evidence

- [HTTP adapter tests](../../extensions/browser/tests/integration/action_receipts.rs) verify that an uncertain response, redirect or unsuccessful focus cannot cause another dispatch. The ordinary suite also checks that a dropped manager releases the session and allows the supervised child to process its shutdown signal. [Endpoint tests](../../extensions/browser/tests/integration/action_receipts/endpoints.rs) cover history, dialog, file and credential input, plus cancellation during screenshot and download reads. An isolated macOS check confirmed that PinchTab and its Chrome descendants exited after the owner was dropped without explicit shutdown.
- [Session tests](../../extensions/browser/tests/unit/session/actions.rs) exercise ownership, cancellation, late popups, handoff, file fetch, diagnostics and bounded output. [Gateway tests](../../extensions/browser/tests/integration/e2e_mock.rs) check the text and attachment boundary.
- [Live activation](../../extensions/browser/tests/integration/activation.rs) and [tab navigation](../../extensions/browser/tests/integration/tab_navigation.rs) run on loopback with new Chrome profiles. The dialog scenario checks that a redirect during a wait stops the batch before the answer reaches the new page, then a separate dismissal reaches the observed dialog. [The full workflow](../../extensions/browser/tests/integration/e2e_pinchtab.rs) adds uploads, credentials, a live gateway and handoff. The [incident analysis](../postmortems/0010-browser-action-replay.md) distinguishes reproduced behavior from the original report.

Run the ordinary suite with `cargo test --locked -p om-ext-browser --all-features`. For the live suite set `OMACHINE_BROWSER_PINCHTAB_BIN` to the pinned PinchTab 0.15.2 binary and `OMACHINE_BROWSER_CHROME_BIN` to Chromium or Chrome, then run `cargo test --locked -p om-ext-browser --all-features --test integration -- --ignored --test-threads=1`.
