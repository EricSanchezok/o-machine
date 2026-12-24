# Valid camera photos lost both previews and model input

Artifact-Version: 1

## Executive summary

A phone could send a photo successfully while the library showed a placeholder and a vision model received a text description of an unavailable attachment. The original remained intact. Shared still decoding now serves both paths under separate output policies.

## Summary

A report from a Huawei phone included an unavailable library tile. Synthetic HEIC data reproduced the missing preview and missing inline model image without using the user's camera roll. A screenshot alone cannot establish the encoding of an individual source file.

## Timeline

An authenticated loopback request returned no rendition for a valid HEIC upload. A mobile test could not obtain a library tile and a model accepting JPEG received no image. After shared decoding was added, Android 8 still rejected the original, while Android 16 read the container dimensions and failed to decode pixels. An additional disconnect test exposed an online requirement when caching a locally rendered viewer image.

## Root cause

The import path trusted a camera filename. Several consumers independently treated a few conventional formats as the complete list of readable images. The mobile request path also coupled preview eligibility to upload optimization. Tests based on native PNG and JPEG did not exercise the distinction between recognition, decoding, presentation and transmission.

## Guardrails

- [Still fixtures](../../crates/raster/tests/unit/stills.rs) cover rotation, transparency, high bit depth, grid budgets, misleading hints and malformed inputs.
- [Gateway](../../crates/gateway/tests/integration/blob_previews.rs) and [Homie](../../apps/homie/core/tests/integration/preview_cache.rs) check authorized renditions and original integrity.
- [Oracle](../../crates/oracle/tests/unit/media.rs) checks actual output bytes for both user and tool attachments and switches model capabilities against a shared cache. A [loopback test](../../crates/oracle/tests/integration/openai_chat.rs) decodes the image from the outgoing request.
- [Roamie](../../apps/roamie/core/tests/integration/runtime/photo_previews.rs) exercises offline originals, server fallback and legacy transfer limits. [Android](../../apps/roamie/mobile/modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/PhotoPreviewTest.kt) and [Apple](../../apps/roamie/mobile/tests/apple/MediaProbe.swift) check private import, display and original export.
