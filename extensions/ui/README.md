# Interactive answers

Install a [bundle](../../scripts/build-extension-bundle.mjs) containing [the manifest](extension.toml) and `oms-ext-ui` on the machine that composes the answers. The package is `omachine/ui`. It requires storage access and no provider key. The [capability catalog](src/host/catalog.rs) is available to Foreground and Bots. The recipients use their own installed renderers.

## Try a calculator

Ask for a day pass calculator that starts with two passes at $15 each, supports one through eight passes and prepares a draft. In [Homie](../../apps/homie/README.md) or [Roamie](../../apps/roamie/README.md), change the quantity and choose **Continue in chat**. Edit the draft before sending.

The `compose` input for that result can be as small as

```json
{
  "layout": "<Slider id=\"qty\" label=\"Day passes\" min=\"1\" max=\"8\" value=\"2\"/><Metric label=\"Total\" value=\"${total}\"/><Continue message=\"I would like {qty} passes for ${total}.\"/>",
  "program": "return {total: state.qty * 15}"
}
```

Composition validates the layout and program syntax, stores the complete document and returns a temporary [presentation reference](../../docs/specs/0055-message-presentations.md). Deliver its file ID in the ordinary message's `presentation` argument alongside independently useful text. For this example the text can explain the per-pass price and initial total. This explicit delivery attaches the document and dependencies to message history. Unsent documents follow ordinary temporary blob retention.

## Document and resource ownership

The versioned [contract](src/contract.rs) uses the existing presentation envelope with format `om-ui-v1`. The [compiler](src/compiler/mod.rs) accepts a constrained XML component grammar. A document can describe static content, local controls and data bindings, or an isolated synchronous calculation. All three produce the same [native view](client/contract.ts).

Use a full content address for a large layout or program. Each named data or image input references an existing file. Include only data intended for the recipients. The compiler puts the component tree in the document and the program in a separate asset. Each resource descriptor maps to the same position in the ordered asset list. Do not put credentials or private tool output in a layout or program. A reader with access to the document may inspect its assets.

The [loader](src/client/resources.rs) verifies the document and each bounded file, parses JSON and re-encodes still image previews. Only explicit message attachments enter the conversation file library. A client without the format or required access can read the text. An unavailable resource or calculation failure leaves the original text readable.

## Interaction and safety

The [interpreter](src/javascript.rs) creates a fresh QuickJS context on a worker. Its inputs are control values, one local event, declared JSON data and private memory. Return a JSON object of named display values. Update memory only on explicit changes or presses because opening the same answer can repeat initialization. The host supplies no application APIs, network, filesystem, module loader or job runner. The calculation cannot choose a control service or invoke an action.

The [client runtime](src/client/mod.rs) validates the view and holds the write permit through the host's revision check and save. Prepared documents live in a bounded memory cache. A cold reader needs the machine to load a cache miss. Local edits are private to the pairing, conversation, message and document. They survive reopening on that device, subject to bounded retention and unpairing.

Only the reader can add an editable draft or initiate a [Todo review](../todo/src/completion.rs). A review requires exactly one compatible provider. The host fetches the current item, displays it for confirmation and rechecks the owner, object and revision before a conditional update. An uncertain outcome requires checking the current task. There is no automatic write retry.

The [architecture decision](../../docs/decisions/0095-local-interactive-answers.md) documents the native rendering approach and its sources.

## Verify delivery

Use a disposable OMS with the UI extension and a real model, two independently paired companions, and a text-only reader. Keep sample data synthetic.

1. Ask for the day pass example above from the Android emulator. Check that the text and the price agree. Change the quantity to six. Continue into a draft and check that no message is sent. Reopen the conversation and check the quantity.
2. Add latency to the emulator's transport, load the view and then disconnect. Change the quantity to seven. A warm view should show $105. Restart the application offline, check the readable fallback, then reconnect and verify the saved value.
3. Ask for a comparison of two travel options in the Homie panel. Change a selection and check the chart and total together. Append the result to an existing draft and reset the view.
4. Attach a JSON array of city and price records. Ask the model to send a filterable table to a test Bot. Open the same Bot conversation on both devices. Filter on different cities and verify that drafts and filters stay independent. Confirm that text-only readers receive the explanation.
5. With a disposable Todo list, ask for a completion control bound to a current item and revision. Cancel a review and inspect the unchanged list. Confirm once, verify the single status change and check that the same stale target can no longer be used.
