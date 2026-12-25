# Share still image decoding and keep original attachments

## Status

Accepted
Class: architecture

## Context and Problem Statement

A camera can store HEVC or AV1 pixels in an image container even when a picker reports JPEG. An uploaded original may outlive the client that created it. The gallery, a recipient's device and a vision model can each support different encodings. Treating the upload optimizer's inputs as a preview or model allowlist made valid photos unreadable.

## Decision Drivers

- Keep the user's original address, grants, bytes, retention and explicit file actions intact.
- Support already stored photos and devices without a suitable platform decoder.
- Bound work before allocating image buffers. Keep image codecs out of the kernel, storage and transport-only clients.
- Keep model capabilities and request budgets independent of UI resolution and cache lifetime.

## Considered Options

1. Convert every camera photo to JPEG on import.
2. Generate and persist a second, normalized blob for every upload.
3. Recognize and decode stills in the existing raster library. Let each consumer select its output and cache policy.

## Decision Outcome

Use option 3. The library distinguishes a type hint from a successful decode. Conventional codecs share dimension, metadata and progressive scan checks. High-efficiency stills use [Heifer](https://docs.rs/heifer/1.9.0/heifer/) with only the HEIC and AVIF decoder features. Its [preview decoder](https://docs.rs/heifer/1.9.0/heifer/struct.PreviewOptions.html) applies container transforms and fits the primary still while converting supported color spaces to sRGB. Unknown profiles may retain the coded color. A single worker decodes each image. Canvas, grid accumulator, decoded frame and derived graph limits bound different costs. These limits exclude codec scratch space and do not guarantee a process-wide ceiling.

Gateway serves standard renditions under the original grant. Roamie can also render a verified local copy and fall back to an authorized rendition after local failure. Native exporters use the platform decoder or a successful bounded compatibility decode. Only the original bytes go to the destination. Oracle starts from the original and keys its compiled output by the accepted image formats and media policy. UI renditions are never model input.

## Pros and Cons of the Options

- Import conversion is simple for new uploads. It loses the original encoding, can discard transparency and leaves older messages unchanged.
- A persisted copy avoids another decode at the cost of extra storage, migration, reference tracking and authorization rules. A single resolution also couples model input to presentation.
- Shared decoding adds decoder code to image consumers. It retains the existing cache lifetimes, handles old attachments, and lets a smaller device use a server-rendered preview without downloading a large original.

## Links

- [Still image acceptance criteria](../specs/0064-still-image-compatibility.md)
- [Raster admission](0092-raster-decode-budgets.md)
- [Authenticated renditions](0090-blob-previews.md)
- [Inference media](0014-multimodal-media-pipeline-and-context-lifecycle.md)
