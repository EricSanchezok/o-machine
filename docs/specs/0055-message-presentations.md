# Message presentations

Artifact-Version: 1
Status: Implemented

## Intent

Carry an optional, reusable presentation with a readable message across human and internal conversations. Preserve explicit speaking, channel ownership and the separate lifetimes of durable messages and temporary work. See [ADR 0080](../decisions/0080-message-presentations.md).

## Contract

### Messages and documents

A message can have one reserved `Part::Data` with `kind = "presentation"`. Include at least one nonblank `Part::Text` that makes sense by itself. Normal attachments and unrelated data parts retain their order. Sender attribution cannot satisfy the text requirement.

The v1 reference contains only `version` (1), `format` and `blob_id`. The blob is an immutable JSON document with MIME type `application/vnd.omachine.presentation+json`. An example document follows.

```json
{
  "version": 1,
  "format": "chart",
  "content": { "values": [3, 4, 5] }
}
```

- The format matches `[a-z][a-z0-9-]{0,63}` and identifies the renderer contract. The reference and document must agree on version and format. A new incompatible renderer contract needs a distinct format identifier.
- The UTF-8 document fits in 256 KiB, including its nonempty `content` object and optional `assets` array. Each of at most 32 distinct assets is an existing canonical `sha256:<64 lowercase hex>` blob ID, as is the document ID. Arrays and objects inside the content root may nest up to 64 levels. The kernel follows only the flat asset manifest. References and document envelopes reject unknown fields.
- The renderer owns the content vocabulary and validates it before use. Display confers no permission to execute code, invoke tools or perform actions. A missing asset or renderer failure must leave the text usable.

### Routing and retention

- The optional `presentation` argument to `send`, `talk`, `spawn` and `patch_bot` takes the document ID. Use `text` for the answer. Initial and follow-up messages remain optional. Sending a file or returning arbitrary structured tool data does not trigger display. Foreground still speaks to a human only through `send`.
- Structured inputs use the same reference on Data `Send`, `timeline.submit`, `event.append`, `bot.spawn` and `bot.talk`. Normal sender authorization, Bot policies, priorities, idempotency, reply attribution and speculative execution apply. Client submissions require Control access and, for scoped extensions, the Storage syscall.
- Validate the document and its dependencies before accepting the message. Protect internal deliveries while admission is pending. Accepted messages retain the document and assets under the event owner, including private Bot inputs. Recovery clears abandoned inbox reservations. Intermediate Bot attachments and unused drafts keep their temporary lifetime. Reusing an idempotency key cannot replace the original message or retain an alternative draft.
- Only the reference enters the message and ordinary model context. Shared Data telemetry omits presentation arguments from the four messaging tools and reserved presentation parts from tool results. Internal execution records and the Extension Plane keep their original payloads.

### Client negotiation

The optional `x-o-machine-presentation-v1` request header advertises a comma-separated set of format identifiers on each `POST /v1/control`, `WS /v1/data` and `WS /v1/signal` upgrade. The maximum header value is 1024 bytes. Absent, duplicated or malformed headers select the legacy response.

A reader needs Control access and existing blob authorization. Advertising a format grants neither. Unsupported formats or reference versions fall back to text and ordinary attachments. Apply the same policy to live delivery, sync, history pages, search, event neighborhoods, Bot anchors, and Control Plane event signals (`WS /v1/signal` and embedded `Gateway::open_signal_stream`), while internal bus subscribers and the Extension Plane (`WS /v1/extension`) keep original payloads. Filtering affects only the reader's copy. Event IDs, pagination, routing and unrelated extension data remain unchanged.

Upgrade the OMS before enabling a producer. A server predating v1 treats the part as generic data and cannot retain the document or project the message for older readers. Existing readers need no upgrade to keep receiving the text.

Rust clients default to no advertised formats. Parse or build the supported list in `ClientConfig.presentation_formats` before creating the client. `BlobsApi::upload_presentation` returns a reference. Add `reference.into_part()` next to the text on structured writes. On read, use `Presentation::from_message` and `BlobsApi::download_presentation` to retrieve and verify the document without invoking its producer.

## Plan

Define the reference and validation in `proto`. Centralize message construction and resource retention in the kernel. Negotiate delivery at the gateway and SDK boundary. Keep renderer implementations and business actions separate.

## Verification

Exercise authenticated and legacy clients against the same ledgers. Check malformed inputs, size limits, tool dispatch, replay after restart, queue delays, concurrent retries and authorization without an external inference service.

## Evidence

- [Protocol tests](../../crates/proto/tests/unit/presentation.rs) cover wire shape, fallback, malformed input and bounds.
- [Kernel tests](../../crates/kernel/tests/integration/presentation.rs) exercise the four tools, peer delivery, compact model context, queue admission, embedded clients, idempotency and expiry.
- [Gateway tests](../../crates/gateway/tests/integration/presentation.rs) cover authenticated SDK transfers and simultaneous readers on real loopback HTTP and WebSockets.
- [Persistence tests](../../crates/storage/tests/integration/presentation.rs) check concurrent retries, a replaced file, and reopening SQLite and the file store between delivery and Foreground processing.
