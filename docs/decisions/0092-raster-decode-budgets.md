# Share raster admission across image consumers

## Status

Accepted
Class: architecture

## Context and Problem Statement

Previews, upload optimization and model input processing all inspect image metadata before allocating pixels. Codec support for generic allocation limits varies. An output byte count alone cannot bound metadata or progressive scans. Client builds must remain independent of both the server and model inference.

## Decision Drivers

Check container bounds before metadata lookup. Apply the same codec safety checks to every native Rust decode path. Keep rendering, scheduling and file policy local to each consumer. Avoid making the protocol or client-only SDK depend on image codecs.

## Considered Options

1. Apply format checks independently to each caller.
2. Add the codecs to the shared wire library.
3. Share a small synchronous raster library used only by image consumers.

## Decision Outcome

Use option 3. A caller supplies the decode budget and animation policy. The library validates container ranges, dimensions, decoded size and progressive scan cost before admitting a decoder. A consumer that needs a still skips animation. The inference path can request a representative frame. Consumers keep their own source byte limits, work queues, transformations and failure handling.

## Pros and Cons of the Options

- Per-caller checks keep dependencies local but allow limits to drift or disappear in a less visible entry point.
- A wire-library implementation would give every client a consistent path at the cost of adding codec dependencies to transport-only builds.
- An independent library adds a workspace package and an extra JPEG header inspection. It keeps the resource contract testable independently of session state. Admission estimates bound the accepted geometry and work, without promising a process-wide memory ceiling.

## Links

- [Decode budget tests](../../crates/raster/tests/unit/main.rs)
- [Image previews](0090-blob-previews.md)
- [Inference media](0014-multimodal-media-pipeline-and-context-lifecycle.md)
