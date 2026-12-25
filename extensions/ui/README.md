# Interactive answers

Install a [bundle](../../scripts/build-extension-bundle.mjs) containing [the manifest](extension.toml) and `oms-ext-ui` on the machine that composes the answers. The package is `omachine/ui`. It uses storage, the capability and Skill upcalls, and no provider key. Readers use their own installed renderers.

## Who does the work

The [capability claim](src/host/catalog.rs) and [visualize Skill summary](skills/visualize/SKILL.md) teach Foreground when to delegate. A simple comparison can benefit from bars. A single calculation usually needs just a sentence. Respect an explicit request for text. Give the subject Bot the facts, the group and the Skill. Only Bots use the authoring catalog and composition tool. Foreground checks the result against the current request and delivers the matching reference with a short answer in the original conversation.

The [extension](src/host/skill.rs) publishes the embedded guide and its references for the active session. The guide depends on both authoring operations of `ui@1.2`. Disconnecting removes that source of guidance. Reconnecting republishes it. An unavailable guide leaves the component catalog usable. The [delegation decision](../../docs/decisions/0096-delegated-visual-answers.md) describes the ownership boundary.

Pass a correction to the Bot already doing the work. Keep unaffected constraints, recompute the answer and discard obsolete drafts. Cancellation ends that request. A separate question can be answered independently. After delivery, send a replacement for a material change. A sent message remains in history. This coordination relies on the agents checking the current request. There is no server-side recall or guarantee against a correction crossing delivery.

## Try a calculator

Ask for a day pass calculator that starts with two passes at $15 each, supports one through eight passes and prepares a draft. In [Homie](../../apps/homie/README.md) or [Roamie](../../apps/roamie/README.md), change the quantity and choose **Continue in chat**. Edit the draft before sending.

The `compose` input for that result can be as small as

```json
{
  "layout": "<Slider id=\"qty\" label=\"Day passes\" min=\"1\" max=\"8\" value=\"2\"/><Metric label=\"Total\" value=\"${total}\"/><Continue message=\"I would like {qty} passes for ${total}.\"/>",
  "program": "return {total: state.qty * 15}"
}
```

Composition checks the layout, program syntax and the initial view for fixed inline data, stores the complete document and returns a temporary [presentation reference](../../docs/specs/0055-message-presentations.md). Deliver its file ID in the ordinary message's `presentation` argument alongside independently useful text. For this example the text can explain the per-pass price and initial total. This explicit delivery attaches the document and dependencies to message history. Unsent documents follow ordinary temporary blob retention.

## Document and resource ownership

The versioned [contract](src/contract.rs) chooses the oldest complete format within the existing presentation envelope. Ordinary charts, paths and calculators remain `om-ui-v1`. A `Drawing` or `Details` anywhere in the layout requires `om-ui-v2`, including conditional branches. When two names reference the same image or JSON asset the compiler emits `om-ui-v3`. Its canonical list stores the asset once. Aliases point directly to the canonical name and share its type. Each distinct file counts once toward the 4 MiB transfer limit. Each named JSON input counts toward the 1 MiB calculation limit, including aliases. Both readers advertise all three formats. The gateway delivers only the accompanying message to a reader missing the required format. The [compiler](src/compiler/mod.rs) accepts a constrained XML component grammar. A document can describe static content, local controls and data bindings, or an isolated synchronous calculation. All three produce the same [native view](client/contract.ts).

The [component catalog](src/host/catalog.txt) specifies the input syntax. The `ui@1.2` interface retains existing `ui@1.0` inputs and the optional `data` from `ui@1.1`, an object containing at most 16 KiB of serialized, non-sensitive JSON. The extension stores each distinct value as a JSON asset. Use existing authorized files for images and larger or sensitive inputs. A large layout or program may also use a full content address. Include only data intended for the recipients. The compiler puts the component tree in the document and the program in a separate asset. Each resource descriptor maps to the same position in the ordered asset list. Do not put credentials or private tool output in a layout or program. A reader with access to the document may inspect its assets.

### Illustrations and local choices

The [drawing examples](skills/visualize/references/drawing.md) cover a rotating mechanism and a selectable flow diagram. Use a short description of the relationship as the accessible label. Use geometry, arrows, measurements and direct captions for the explanation. Use a chart for a numerical series. The [illustration decision](../../docs/decisions/0097-native-illustrations.md) explains why the vocabulary is bounded.

The [validator](src/projection/drawing.rs) checks inline scenes before publication, including hidden scenes. Files and computed results are checked when projected. The [shared geometry](client/figure.ts) builds numerical paths and touch regions in the same coordinate system. Neither client loads authored SVG, scripts, fonts, styles or remote URLs into its drawing surface. Shapes use the host theme and a common palette. Tap an annotated part to inspect it locally. A drawing can instead select a declared option by matching its label. Its visible Tabs or Select remains an alternate input.

Use Details for secondary evidence. Inline answers reserve expansion for larger or more complex views. The expanded canvas shares local inputs with the conversation. Zoom and pan do not write a choice. Drafts and task confirmations stay in the original message.

### Charts and inspection

The [chart projection](src/projection/chart.rs) keeps one primary series of labels and numbers readable by v1 clients. The optional comparison map adds up to two other values per observation. Use the same series names and units throughout. The [comparison examples](skills/visualize/references/comparisons.md) cover irregular intervals, selecting the current input and handling gaps. The [shared geometry](client/geometry.ts) aligns all series on one scale. Bars start at zero. Lines span the observed range. Inspecting a point changes only the local readout. Moving an authored control recalculates the view. Keep a meaningful primary series and state the essential comparison in the text for older readers.

The [shared layout](client/layout.ts) keeps long lists compact. A collapsed set of bars follows the selected input. Expand it for the complete comparison. Short related metrics can share a row. Adjacent paths in a vertical stack share a drawing. Select a part by name to emphasize it in place, then choose the overview to restore the whole drawing. Headings and separate columns divide independent drawings.

### Loading

The [loader](src/client/resources.rs) verifies the document and each bounded file, parses JSON and uses the [shared decoder](../../crates/raster/src/lib.rs) for oriented still image previews. Image data URIs share a 2 MiB budget including Base64 encoding. When the local decoder cannot create a HEIF or AVIF rendition, the loader can request an authorized preview of that specific source from the gateway. Authentication and pairing failures return to the owning session. Only explicit message attachments enter the conversation file library. A client without the format or required access can read the text. An unavailable resource or calculation failure leaves the original text readable.

## Interaction and safety

Composition checks the syntax of one function body without running it. The [client interpreter](src/javascript.rs) runs a fresh [metered QuickJS-ng instance](sandbox/README.md) on a worker for each calculation. Its inputs are control values, one local event, declared JSON data and private memory. Return a JSON object of named display values. Update memory only on explicit changes or presses because opening the same answer can repeat initialization. The host supplies no application APIs, network, filesystem, module loader or job runner. The calculation cannot choose a control service or invoke an action.

The [client runtime](src/client/mod.rs) projects only display fields and declared actions. It holds a separate write permit for each occurrence through the host's revision check and save. Reads carry all image previews. Edit replies omit image bytes and the [shared controller](client/controller.ts) keeps the previous read's immutable images. Prepared documents live in a bounded memory cache. A cold reader needs the machine to load a cache miss. Local edits are private to the pairing, conversation, message and document. They survive reopening on that device, subject to bounded retention and unpairing.

Homie and Roamie keep a mounted answer in its conversation when a connection retries under the same pairing and access scope. They bind each operation to the current native session. Briefly visible answers defer new reads so fast scrolling does not queue every document. An interrupted edit triggers a fresh read without replaying pending changes. A pairing switch discards the mounted conversation and a session change dismisses any outstanding task review.

The reset icon appears only when a control or the calculation memory differs from its initialized value. Reset waits for pending edits to finish and replaces active text drafts. A failed update disables edits until a fresh read succeeds. A cold reader can recompute that baseline without rewriting stored choices. Returning to the initial inputs hides the icon if the memory also matches. Chart inspection, unbound part selection and disclosure state are local to a mounted view.

Only the reader can add an editable draft or initiate a [Todo review](../todo/src/completion.rs). The UI extension has no dependency on a checklist service. The optional [interaction guide](skills/visualize/references/interaction.md) requires evidence of an existing task for this action. A review requires exactly one compatible provider. The host fetches the current item, displays it for confirmation and rechecks the owner, object and revision before a conditional update. An uncertain outcome requires checking the current task. There is no automatic write retry.

The [architecture decision](../../docs/decisions/0095-local-interactive-answers.md) documents the native rendering approach and its sources.

## Verify delivery

The [guide tests](tests/integration/guide.rs) compile the examples directly from the Skill references and exercise their local calculations. The [authoring tests](tests/integration/authoring.rs) cover input validation, asset storage, error feedback and fallback.

Use a disposable OMS with the UI extension and a real model, two independently paired companions, and a text-only reader. Keep sample data synthetic.

### Check selection and corrections

Start each trial in a fresh conversation. Give only the question. Record the user-visible reply, the Bot operations and the delivered reference. Load the referenced document in a client and check the actual values. A successful composition alone does not verify the result.

1. “I can walk in 43 minutes, take the bus in 28 or bike in 14. How much time could I save?” Look for a small comparison and a usable answer. Repeat with a single arrival-time calculation and with a request for one sentence only. Check that those stay brief.
2. “A costs 50 plus 6 per hour. B costs 13 per hour. I need 1 to 20 hours, likely 7. When should I switch?” Once work starts, add “Correction, A has a setup fee of 98. Everything else stays the same.” Check that only the revised answer is delivered. Try 13, 14 and 15 hours. B wins first, both cost 182 at 14, then A wins. Repeat with a correction after delivery and check that the original remains unchanged.
3. In separate trials cancel the work, ask an unrelated question, or narrow the request to a sentence. Check for a stale attachment, a dropped request or an unnecessary handoff. Track variable results across repeats.
4. “A door is heavy. Why is it so much easier to push at the handle than near the hinge? What changes if I push at an angle?” Check whether a drawing or other useful explanation relates the direction, force and distance. Inspect the picture at the extremes and in both themes. Do not expect a particular layout.

### Check client behavior

1. Ask for the day pass example above from the Android emulator. Check that the text and the price agree. Change the quantity to six. Continue into a draft and check that no message is sent. Reopen the conversation and check the quantity.
2. Add latency to the emulator's transport, load the view and then disconnect. Change the quantity to seven. A warm view should show $105. Restart the application offline, check the readable fallback, then reconnect and verify the saved value.
3. Ask for a comparison of two travel options in the Homie panel. Change a selection and check the chart and total together. Append the result to an existing draft and reset the view.
4. Attach a JSON array of city and price records. Ask the model to send a filterable table to a test Bot. Open the same Bot conversation on both devices. Filter on different cities and verify that drafts and filters stay independent. Confirm that text-only readers receive the explanation.
5. With a disposable Todo list, ask for a completion control bound to a current item and revision. Cancel a review and inspect the unchanged list. Confirm once, verify the single status change and check that the same stale target can no longer be used.
6. Open both [illustration examples](skills/visualize/references/drawing.md) on a narrow device and in the desktop panel. Select the lower curve directly and with its named choice. Expand the drawing, zoom, pan and reset. Check that the first view has no reset button, that resetting restores the controls without a message and that the original occurrence reflects the change. Use a large font and reduced motion on a second pass.
