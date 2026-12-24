# Meter the complete calculation interpreter

## Status

Accepted
Class: architecture

## Context and Problem Statement

[Local interactive answers](0095-local-interactive-answers.md) require a synchronous calculation language on clients and a syntax check on the producer. A time check in a JavaScript instruction loop cannot bound time inside every native primitive. Cancelling the wait for a blocking worker can leave the worker and its permit occupied. The producer needs a structural guarantee that composition cannot evaluate an authored expression.

## Decision Drivers

- Preserve existing synchronous calculations, native rendering, text fallback and offline use on desktop and mobile.
- Keep application handles and service credentials outside the interpreter.
- Bound compilation, built-ins, result conversion and worker occupancy independently of cooperative JavaScript interrupts.

## Considered Options

- Continue using native engine interrupts and time out the caller.
- Launch one disposable operating system process per calculation.
- Execute a fixed import-free interpreter under instruction and memory limits on all targets.

## Decision Outcome

Use the [pinned QuickJS-ng guest](../../extensions/ui/sandbox/README.md) under the Wasmi interpreter. The only shared artifact is the compiled engine module. Each operation uses its own bounded WebAssembly store. The producer compiles a single strict function body and checks its source span without evaluating it. Clients repeat the check, disable nested compilation and supply only four JSON arguments. Fuel slices enforce a wall-clock check even during built-ins, with a separate total fuel limit. Store exhaustion, a trap, a timeout or an invalid result discards the operation. Keep the existing revision check and save inside the per-occurrence permit. Limit compute workers separately from resource transfers.

## Pros and Cons of the Options

- Native hooks have low overhead but cannot interrupt all native work. A caller timeout alone leaves work running.
- Child processes allow forcible termination but require operating system facilities unavailable to ordinary mobile applications.
- The metered interpreter covers compilation and built-ins on all supported clients without JIT or platform entitlements. It adds startup cost and a pinned, reproducibly built artifact. Each upgrade must recheck the engine-specific source-span inspection and representative mobile calculations. Large calculations can still reach the budget and fall back to text.

## Links

- [Interactive answers contract](../specs/0061-interactive-answers.md)
- [Failure analysis and regression coverage](../postmortems/0014-answer-execution-boundary.md)
- [Wasmi interpreter](https://github.com/wasmi-labs/wasmi)
- [QuickJS runtime and interrupt handling](https://bellard.org/quickjs/quickjs.html)
