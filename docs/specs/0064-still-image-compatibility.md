# Still image compatibility across attachments

Artifact-Version: 1
Status: Implemented

## Intent

People can send a camera photo, see it in a draft, chat and library, open it from another device and ask a vision model about it. Existing attachments benefit from the same support without a storage migration, a client-specific converter or a new tool.

## Contract

- Keep original attachments, names in history, addresses, grants, retention and explicit downloads intact. Reuse the [attachment delivery contract](0060-conversation-attachments.md). Derived images never become new attachments.
- Recognize bounded still images by their content, including HEIC and HEIF photos, AVIF and conventional raster formats. Correct the format of new camera captures before offering upload optimization. Keep the file path available for unsupported sources. Preserve explicit original sends and avoid flattening animations during preview or upload.
- Reuse one decode boundary for orientation, color conversion of high-efficiency stills and resource admission. Reject malformed, unsupported and excessive inputs. A declared image type or a suffix alone cannot make arbitrary bytes renderable.
- Gateway produces standard thumbnail and viewer renditions. Homie and Roamie request them independently of local upload optimization support. A failed local render cannot hide an available online rendition. No automatic original download for library tiles, no new speculative transfers on legacy servers or in cache-only views.
- Oracle compiles model input from the source under its own dimensions, byte limits and model capabilities. Deliver only bytes and types the target accepts, keep model-specific results separate in cache and retain useful fallback for text-only models. This applies equally to messages and tool results.
- Keep Kernel, BlobStore, public transport and existing client integrations compatible.

## Plan

Separate recognition and bounded decoding in the raster library from encoding in Gateway and Oracle. Align import, local display and remote preview paths in both companion apps. Exercise the existing delivery mechanisms with real encoded images.

## Verification

Check true high-efficiency stills and ordinary photos, mismatched labels, orientation, transparency, high bit depth, malformed files, animations and resource limits. Exercise authenticated previews, cached and legacy paths, byte-exact export, model-specific formats and cache reuse. Run the repository gates and all three Rust workspaces. Check native mobile integration and a real Android emulator where available.

## Evidence

- [Animation tests](../../crates/raster/tests/unit/animation.rs) cover GIF, APNG and nested WebP frames with the decoder built independently. [Still fixtures](../../crates/raster/tests/unit/stills.rs) include synthetic 12 MP AVIF grids and alpha. [Model tests](../../crates/oracle/tests/unit/media.rs) check first-frame conversion and provider-specific output.
- Follow-up runs on Android 8 and 16 each passed eleven native tests including byte-exact export after decode failure. The Apple media probe checked the same fallback and upload intent on the host. A Chromium test with simulated desktop IPC checked that a failed original image does not start a second full download.
- The root, Homie and Roamie Rust workspaces passed formatting, Clippy and tests. The [regression suites](../postmortems/0013-camera-photo-compatibility.md#guardrails) exercise real encoded images, admission limits, grants, old servers and model-specific output. A test decoded JPEG pixels from the request captured by a loopback OpenAI Chat endpoint for a HEIC attachment. No live inference service was involved.
- Android 8 and 16 emulators each passed ten native media tests. The debug app opened historical photos through an authenticated test Gateway, switched images in the library and reopened cached photos after disconnecting and restarting. Both exported files matched the source bytes, including a 4032 × 3024 HEIC labeled as JPEG. The two emulators also previewed an 8.84 MB rotated ImageIO photo in an offline draft. Independent portrait and landscape decodes preserved orientation at 384, 1280 and 2048 pixels.
- Both client frontends passed their checks. A Chromium run with simulated Homie IPC restored the preview after one unsuccessful URL renewal. Swift and Kotlin bindings, Apple host tests and Mac Catalyst API checks passed. These checks do not cover a physical Huawei camera, iPhone or a packaged desktop WebView.
