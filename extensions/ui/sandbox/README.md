# Calculation interpreter

The [Rust host](../src/javascript.rs) embeds `quickjs.wasm.gz`. Release builds and end users need neither a C compiler for the interpreter nor a network fetch. [ADR 0099](../../../docs/decisions/0099-metered-answer-calculations.md) records the isolation model and alternatives.

## Source and ownership

[guest.c](guest.c) is the project adapter for the QuickJS-ng sources in the unmodified [rquickjs-sys 0.15.0 package](https://crates.io/crates/rquickjs-sys/0.15.0). The adapter includes the compiler implementation to inspect the compiled function's exact source span. This access to internal bytecode metadata is private to this pinned build. Review `single_body`, strict parsing and the exception location tests on every engine upgrade. Compiled user bytecode never crosses the sandbox boundary.

[Zig 0.14.1](https://ziglang.org/download/#release-0.14.1) supplies Clang, the WebAssembly linker, compiler support and wasi-libc. The guest defines its own inert file operations and consumes a fixed initialization seed. The rebuild and host both reject any module import. The output includes [third-party notices](THIRD-PARTY-NOTICES) as a WebAssembly custom section.

## Rebuild and verify

Start at the repository root with Zig 0.14.1, Python 3, tar, Node 22.23.2 and the original crate archive. The [script](rebuild.sh) checks the archive digest before extraction and writes only the compressed guest into this directory. A local Cargo cache entry or the [crates.io download](https://crates.io/api/v1/crates/rquickjs-sys/0.15.0/download) works.

```sh
sh extensions/ui/sandbox/rebuild.sh /path/to/rquickjs-sys-0.15.0.crate
git diff --exit-code -- extensions/ui/sandbox/quickjs.wasm.gz
cargo test --locked -p om-ext-ui --all-features
```

The current compressed artifact has SHA-256 `b06b2288a29d7f994d3364791c1ad4d71f8c3450f4a1b3bdfa30ebd3ef079911`. For an intentional change, compare two clean rebuilds and review the source, toolchain, notices and artifact together. Compression bytes can vary with the Node zlib build.

## Boundary

A fresh instance accepts one bounded function body. A zero input length checks syntax only. A nonempty input contains the four JSON arguments. The client accepts one synchronous result and private memory, both serialized within the guest under the same execution budget. The host validates their shape and size before use. It never forwards the interpreter exception text. Drop the entire store on completion or failure. No context, queue, mutable global or allocator survives into another interaction.
