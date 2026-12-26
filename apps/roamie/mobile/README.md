# Roamie on a phone

Roamie opens on a conversation. A person can keep reading while a task runs, send another message, or switch to speech without selecting a different agent. [Ownership](../../../docs/decisions/0064-roamie-mobile-host.md) and [the host contract](../../../docs/specs/0050-roamie-mobile-host.md) apply on both platforms.

## Enter and return

Keep the [launch screen](https://docs.expo.dev/versions/v57.0.0/sdk/splash-screen/) until the first local snapshot or a recoverable startup error. Restore device preferences and the launch pairing before [starting reads](src/bridge/home.ts). A foreground event during initialization cannot imply that the runtime is available. A stopped reader cannot be restarted.

| Entry | First screen | When the destination cannot be verified |
| --- | --- | --- |
| First launch | Scan code, paste a link or open device settings | Keep Paste available after camera denial. A preview shows the claimed machine and expiry. Pair only on confirmation. |
| Launcher after process death | Main conversation of the last successfully activated pairing | Offer saved machines or a new pairing. Preserve the selected machine through network loss. |
| Return from another app | Same route, reading position, quote and text | Recheck device access. Stop hands-free capture when leaving the foreground. |
| Alert, widget or live activity | Resolve the original installation, pairing and target, then load current data | Explain missing access or offline verification. Never substitute the current Bot or a new pairing. |
| Shared file or text | Review the content, machine and destination | Permit cancellation, expire temporary files and require confirmation before submitting anything. |

Before pairing, the same settings page offers language, appearance, system permissions and open-source licenses. Voice input and notification controls appear with a session. A pairing link can interrupt setup. Cancel it or dismiss an error to return to the previous screen. Discard a share with no possible recipient so the next invitation can open.

The machine list offers a copy button for the full ID. If the saved name is empty or just the ID, use O-Machine as the display name. Keep the identity visible when checking a new pairing. Account for names shared by different pairings. Show the channel identifier to distinguish multiple usable connections with the same name on one machine. Do the same for multiple closed connections. An expired connection alone never adds a channel suffix to a replacement. The status and removal confirmation distinguish them. For different machines with the same name it adds a machine ID suffix, expanding a conflicting suffix to the full ID. These labels follow the connection through share review and removal. Only the pairing instance identifies an operation or draft.

After a confirmed credential or identity failure, the affected row shows a pairing reminder. It cannot open a conversation or receive a share. Only show a choice prompt when at least one machine can open. In a recipient picker omit closed connections and management actions. Before removing a connection with queued work, the user must separately confirm discarding the indicated number of local records and attachments. Some sends may already have arrived. Discarding the local queue cannot recall them. See [pairing access](../../../docs/decisions/0069-roamie-pairing-access.md).

The QR and paste flows present the same review. If camera permission is denied, the screen offers pasting as the primary action. On Android the scanner excludes its preview from screenshots, follows device rotation and can be dismissed without scanning. Recheck expiry when the review returns from the background. Rust checks again before redemption.

[Device location](../../../extensions/location/README.md) uses [Android system providers](modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/PhoneLocation.kt) and [Core Location](modules/roamie-core-bridge/ios/System/PhoneLocation.swift). Open **Extensions → Device location** to review the current permission and switch to system settings. Reading the permission never samples a position or requests access. Only a request for this phone's current position may open the system sheet. The app respects the system's accuracy choice and stops collecting when the phone locks or the app moves to the background.

[Android window presence](modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/WindowPresence.kt) keeps an unlocked, started Activity visible during [split screen and system overlays](https://developer.android.com/develop/ui/views/layout/support-multi-window-mode). Starting a permission gesture requires a resumed, focused app window. Stopping, locking, [leaving full screen](https://developer.android.com/reference/android/app/Activity#onUserLeaveHint()) and the [AOSP Home or Overview signal](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/services/core/java/com/android/server/policy/PhoneWindowManager.java) cover the conversation and interrupt audio. A launcher may retain a live Activity without taking a snapshot or sending that signal. Disable [Recents screenshots](https://developer.android.com/reference/android/app/Activity#setRecentsScreenshotEnabled(boolean)) from API 33. Earlier systems temporarily protect the unfocused window. Check live launcher transitions separately on the target device. The cover also hides the conversation from screen readers. A focused activity can resume without receiving another focus event. After Overview, tap a covered inactive split pane to return. Switching between the two panes keeps both readable. [UIKit](https://developer.apple.com/library/archive/qa/qa1838/_index.html) uses the launch artwork on a synchronous background cover.

[ConversationTask](modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/ConversationTask.kt) reserves the React host for one conversation window. A second historical task cannot resume another host. An external tap can arrive during the launch animation. Keep the entry queued until the conversation is visible, then verify its destination. Permission results from before a trip to Home cannot start capture on return. See [the ownership decision](../../../docs/decisions/0085-android-conversation-task.md).

## Daily paths

- The heading combines the machine name with Luce. Tap the name for connection status, the library and shortcuts to shared settings. Open the side menu to switch machines or reach Bots, services, settings and diagnostics. Data-only users can continue reading and writing to their channel without access to Control.
- Read from the latest message. Scroll up to pause following. Drag left for times. Drag a part right and release to reply, or move back before releasing to cancel. Hold for actions on that part, including copying or selecting text, reading a reply aloud and saving an image. Tap a quote to visit the source without losing a draft. When the [list is still measuring](src/features/chat/timeline/messageScroll.ts), allow more attempts while the remaining gap shrinks, up to twelve checks. Stop after two stalls and show the exact message if the list cannot reach it. Dragging, leaving the conversation or replacing the session cancels the jump. Keep an unavailable quoted event visible as a reference. Search [other channels](src/features/chat/ChannelsScreen.tsx) by source. Open a read-only snapshot, load earlier pages or refresh to return to current history. Resolve quotes within that channel only. Both Back controls return to the filtered directory.
- [Library results](src/features/library/libraryPages.ts) retain the measured list during searches. Switching filters retires the previous request. The photo grid and viewer share pages. In mixed results the viewer continues from the last occurrence using a photo filter, without skipping documents in the grid. Retrying a failed continuation uses the same cursor and keeps the current image. Show a total only at the end. Use the same [display name and localized type](src/media/fileType.ts) in the library, draft and conversation. A filename is a title. Classification uses the declared MIME type. [Native export](../ffi/src/file_export.rs) chooses an appropriate suffix independently.
- Compose near the bottom edge. Text, quote and attachment choices remain visible before send. The editor prepares camera and photo selections automatically. The document picker always sends unchanged bytes. Optimization can still preserve the original and its metadata. A pending send has its own delivery state. The chat and transfer list share [one outbox projection](src/features/chat/timeline/outbox.ts). Join progress on both message and attachment IDs. A retry belongs to that staged file alone. A completed stream still needs a verified receipt. Show decimal file sizes and localized file categories, and pass the original MIME type to the viewer. Cleanup of disposable media cannot discard it.
- One working indicator stays below the newest message while a foreground reply with a loaded input is pending. Failures stay beside the affected input. Tap it to open [Activity](src/features/chat/ActivityScreen.tsx). Activity also lists work without a visible input. It can return to the triggering message in the same channel. Mark partial step counts, withhold cross-channel details and offer stop only for [Rust-confirmed targets](../ffi/README.md).
- Open a Bot to follow execution, scroll earlier history or send an instruction. Back ends observation and keeps the directory search or archive selection. The directory refreshes visible entries from newer roster observations without reordering them. Foreground cancellation identifies a turn. Bot stop targets the selected Bot's current work at dispatch. A pending confirmation expires on an observed change of name, status, connection or opening. The server does not provide atomic compare-and-stop. Permanent closure has a separate confirmation with the Bot name. A closed conversation remains readable. Keep local drafts or unconfirmed instructions available for copying and explicit local discard.
- Granting microphone access leaves the microphone closed. Tap the microphone to record in the composer. Watch the level and time, then tap the check mark to send or the cross to cancel. Alternatively, hold and release to send or slide away to cancel. Dictation sends text. Original audio sends a voice message. The last ten seconds count down. At 30 seconds recording stops and keeps the clip for the same send or cancel gesture. A silent clip cannot be sent.
- Tap the phone at the top to open voice chat. The shield opens Voice privacy. Tap Start talking to request microphone access and begin. End the call during preparation to cancel it. The microphone indicator appears on the first input frame, even in silence. The input meter stays visible during recognition, waiting and playback. The collapsed strip shows the current call status. Reopening the call preserves its captions.
- Pause to send a spoken turn. Speak again before submission to add to it. After submission a correction becomes a new message in the same chat. Only a reply attributable to the current request can play automatically. A brief sound can pause playback. Confirmed speech stops it. Ending a call leaves work already submitted to the machine alone.
- Long turns stay on the phone until the endpoint. Multipart dictation requires [compatible Speech](../../../extensions/speech/README.md). The last ten seconds of the three-minute capture budget count down. Exhausting that budget stops the call without sending a fragment. A recoverable recognition or reading error lets you speak again.
- Preview and manual reading use media output. Calls prefer a private device when attached and otherwise use the speaker. Losing headphones during a call stops automatic playback. The reply stays in chat. A new call checks the available devices again.
- To investigate a silent call, use **Connection & storage → Share diagnostic summary** before restarting Roamie. Only the most recent call contributes events, and only for its original pairing. Reconnecting or dismissing the share sheet keeps the trace. The phone keeps up to 64 entries in memory with elapsed milliseconds, call stages and generic output types. The trace omits audio, text, identifiers and device names. Sharing opens the system chooser.
- Open Speech settings to hear the current voice. Search by displayed name or voice ID, preview a choice and adjust speed where supported. Selecting a voice leaves it as a draft until confirmation. Service details show which directions are available. Dictation uses recognition, reading uses synthesis, and voice chat requires both. Sending an original audio message requires neither. Configure [providers and credentials](../../../extensions/speech/README.md) on the machine.
- In a service, select the instance before an operation. Show intended and current values, machine name and shared impact for settings. Read current values again before applying changes. On conflict, show the new value. On an uncertain response, check the result before proposing another write.

The directory resolves extensions and remote services from live Control metadata. The bridge accepts a closed set of typed operations and checks the selected namespace, contract and action on every call. The directory labels extensions without a mobile control surface inline. It never offers arbitrary operations from a contract. Location and notification entries open the existing device-wide settings once, even if several instances are online. A Data-only pairing cannot open management operations. An individual service refusal leaves other permissions and the pairing intact.

Channel search matches the displayed name or full ID. Opening a result reads that exact channel and offers a copy action for the ID. Device and Bot directories keep unique names short. Missing or repeated names carry the last six characters of the ID. A collision falls back to the full ID. Selection, device inspection and notification preferences always use the complete ID. Use Copy device ID in session details to get the original identifier. To-do fields wrap on small screens and use the extension's single-line whitespace rules for comparison and saving.

| Area | Available actions | Write protection |
| --- | --- | --- |
| Machine | Select the default route or model, override or inherit the Bot model, preview and select a shared voice and supported speed | Confirm the machine, recheck the original settings, patch only changed fields and read back. Configuration has no server-side compare-and-set. |
| To-do | Browse by Bot, edit the title, note and status | Supply the list revision. Preserve references and leave the edit open on conflict. |
| Schedule | Browse active and paused jobs, pause or resume an ordinary job | Recheck the identifier, update time, status and owner. Managed jobs are read-only. |
| Memory | Browse recent entries, search and inspect | No impersonation or historical reads |
| MCP | Inspect servers and mounted or filtered tools | No remote process controls, arguments or credentials |
| Devices | Inspect sessions and controller state | No actuator commands |

## Presentation

The [Homie capybara](../../../docs/decisions/0076-roamie-brand.md) identifies the app. Use [BrandMark](src/design/BrandMark.tsx) beside the name on the welcome and About screens. The native splash and the welcome screen share the transparent mark and its default size. The compact layout skips the entrance movement. Open About Roamie in device preferences for the installed version and offline open-source licenses.

A compact [Luce](src/design/artworkLicenses.ts) sphere with two contrasting eyes identifies the conversation. Invert the black sphere in dark mode. The sphere settles on an open-eyed frame after eight idle seconds. Listening and speaking stay responsive to live audio. Hide animation when the surface is covered or the system requests reduced motion. Keep the reading column quiet, with high contrast for text and the primary composition action. Reserve color for actionable state. A failed or pending state also has text. Screen readers announce the purpose of every icon-only action.

[Conversation interactions](../../../docs/decisions/0070-roamie-conversation-interactions.md) define the scope of gestures. The [window overlay host](src/navigation/OverlayHost.tsx) presents menus, sheets and viewers above the active route. The top layer owns Back, touch, keyboard and screen reader navigation. The [Android surface](modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/OverlaySurface.kt) [blocks descendant focus](https://developer.android.com/reference/android/view/ViewGroup#FOCUS_BLOCK_DESCENDANTS) when covered. Exclude [hidden decorations](https://developer.android.com/reference/android/view/View#isImportantForAccessibility()) from Tab navigation. A new layer takes focus from an inactive editor before the first keystroke so the input method stays closed. Each closed layer restores the previous layer without changing the machine or navigating away. The system task switcher still covers private content.

A [photo](src/media/PhotoTile.tsx) opens at its measured bounds. Tap to show or hide controls, double tap or pinch to zoom, pan a magnified image, and swipe between images at the fitted scale. A short vertical pull returns to the photo. A longer pull returns to the current thumbnail position. Reply brings the original event into the conversation editor. Tap a placeholder to open the image. Native views export the original on explicit request.

Open the [library](src/features/library/LibraryScreen.tsx) from the conversation heading to browse files shared in this paired conversation. Search by filename or the text of the message and filter by type. Hold a file for the source message or to add it to the draft. With Control access, tap a photo for its preview, choose View original for full detail, or save and share the original through the system picker. Android rechecks the pairing before writing to the selected destination. A transport restart during the picker leaves the same installation eligible.

Open the library from the main editor's attachment menu to add a selection directly. Review the draft and send when ready. Previously sent files keep the original name and type and use [history references](../ffi/README.md#reuse-a-conversation-attachment). The library works with locally confirmed metadata offline. Missing originals and uncached previews need a connection.

[Photo requests](src/media/photoPreview.ts) carry the current session generation. In the library, main conversation, Bot threads and other channels, a visible photo can request a missing [bounded preview](../README.md#compose-and-transfer-attachments) after 200 ms online with Control access. Each [photo tile](src/media/photoPreview.ts) measures its own time in view across streaming updates. Hiding the row, covering the conversation or going offline cancels pending reads. An attached tile keeps its displayed thumbnail for the same session and photo. Quotes, menus and neighboring gallery pages read only the cache.

The [native photo contract](src/bridge/photo.ts) separates rendition, fit, thumbnail read policy and request ID. Use `cacheOnly` for idle thumbnails, `derived` for visible library tiles and a selected image missing its placeholder, and `allowOriginal` only for a visible chat tile eligible for the bounded legacy fallback. The [viewer window](src/media/photoPages.ts) retains up to five thumbnails and completed adjacent views. An adjacent button step slides on the UI thread. A completed swipe, a longer jump and reduced motion all settle directly. Retrying replaces the failed request even if a thumbnail also arrived. The conversation and library supply their own actions.

The viewer takes the photo session from its owning route before rendering in the window overlay. A path change renews requests, including ones that previously failed. The active image and its strip can [keep displayed derivatives](../../../docs/decisions/0094-mobile-viewer-lifetime.md) for the same confirmed blob on the same pairing. Leaving that view releases its bitmap. A new pairing never inherits a display or request.

For a Bot rename, hold the proposed text locally. After opening the conversation, only observations from that Bot can update its title. If another device changes it, review the new name before saving the draft or choose the latest name. The existing OMS rename operation has no conditional write, so a concurrent change during dispatch can still win. Permanent closure remains in effect across retries.

In a [Bot conversation](../../../docs/decisions/0071-roamie-bot-conversations.md), tap input text to reveal actions. Reuse plain text from this device only in an empty editor. In messages delegated by the main conversation or another Bot, a compact attachment label stands in for a parenthesized blob reference. A caption can omit the label if it accompanies that exact picture. Tapping the input reveals the original text. Copy always preserves it. The Bot's reply offers copy and native share actions. Preserve partial or failed preview markers until the final message replaces the preview.

Open [execution details](src/features/chat/progress/ProcessSheet.tsx) to see operations, outcomes and elapsed time. Tap a step to reveal its original name and duration. Only [known exact tool names](src/features/chat/timeline/stepDescriptions.ts) get a translated label. Unknown operations use a neutral label and retain their full name in the disclosure. The main conversation reports a reply phase without inventing names for anonymous steps.

Let assistant messages use the reading column, including replies with only a list. Display [quote previews](src/features/chat/timeline/messageText.ts) from the same channel. Render inline labels from assistant Markdown, keep user text and filenames literal and copy the unmodified source. Link labels and quoted image thumbnails use local data only.

Read the [history cursor](../README.md#deliver-and-observe) from the same snapshot as the rows. Main, Bot and read-only channel conversations invert the native viewport to start at the newest row. Only the presentation array is reversed. Reading older messages pauses following. A floating arrow appears after a substantial scroll or when reading a separate history page. All three share [scroll thresholds](src/features/chat/timeline/useConversationList.ts) and a [history boundary](src/features/chat/messages/HistoryBoundary.tsx). Reserve the height of the paging action when the final page arrives. Keep the main conversation's first date with that outer boundary. Retained messages older than a gap still need an inline paging action at the cursor. On an [Android trim request](https://developer.android.com/reference/android/content/ComponentCallbacks2) at background pressure or legacy running-critical levels, or an [Apple memory warning](https://developer.apple.com/documentation/uikit/uiapplication/didreceivememorywarningnotification), keep the newest 24 rows plus protected speech, delivery and unsynchronized rows. Simply hiding the app does not trigger a trim.

When Android recreates the window after a font or display size change, restore the [navigation path](src/navigation/routes.ts) only in the same running app and pairing. Reopen the Bot with a fresh reader. Reopen the catalog for an extension and the machine list for a new pairing so previous actions and invitations cannot carry over. A cold launch still opens the main conversation.

On [Android 12 and newer](https://developer.android.com/develop/ui/views/theming/darktheme), mirror the local appearance to the [per-application night mode](https://developer.android.com/reference/android/app/UiModeManager#setApplicationNightMode(int)) when saving or restoring preferences. The OS draws the next starting window before the process reads storage. [Automatic mode clears the per-app override](https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/services/core/java/com/android/server/UiModeManagerService.java#960). On older Android, skip the static system preview and transition directly to the first themed frame. Keep the foreground ready check in both paths.

The shared canvas, icon backgrounds, sphere, eyes and accent live in [identity.json](src/design/identity.json). The Android widget uses the same surface and text colors. It measures each instance with the current font scale, retaining the action and time when space is tight.

After changing the [brand master](../../../docs/assets/o-machine-master.png), run the following from this directory. Check in the generated PNGs. Normal builds use them directly.

```sh
uv run --with pillow --with numpy python3 ../../../scripts/generate-icons.py --roamie
npm run verify:brand
```

Check the Android launcher with themed icons both on and off. Verify the small notification silhouette at each density. Inspect the default, dark and tinted iOS app icons in the generated asset catalog. Cold-start an unpaired device and a paired device in both appearances. The first opens the welcome screen. The second goes directly to the conversation.

Use the system text scale and keep 48 logical units available for each adjacent action. Let controls wrap or stack before shortening a label. Insets and the keyboard determine the lower edge of the composer. On short screens, review files and replies together in a scrollable sheet. Keep its heading and close action visible while scrolling unless the keyboard leaves less than four touch rows. In that case, preserve the recipient, editable text, selection and send controls. Keep Android fullscreen editing and the native underline disabled in `Field`. Keyboard focus changes the visible surface tint without a border or glow. A focused photograph shows a magnifier over its pixels. The [Android theme](plugins/android-theme.cjs) opts out of the [default rectangular highlight](https://developer.android.com/reference/android/view/View#setDefaultFocusHighlightEnabled(boolean)) on the larger touch target. Reduced motion, backgrounding and hidden routes suspend decorative movement.

Device preferences control English or Simplified Chinese and light or dark presentation. Follow the system by default. Localize dates, durations, amounts and all user-facing system entries. Keep received messages, server names and identifiers intact.

A confirmed Bot send keeps its recipient while you navigate. A system share opens over the current conversation. Cancelling it preserves the unsent selection. Back asks before discarding selected Bot attachments. Once a send starts, its private files stay available until the delivery settles. Reopening an editor waits for that recipient's previous submission to finish. A missing receipt leaves a retryable draft. [The delivery decision](../../../docs/decisions/0072-roamie-confirmed-bot-delivery.md) explains which operations end when a page closes.

## Notifications

See [distribution and verification](modules/roamie-native-notifications/README.md) for registered channels, relay policy, opt-in, and the separate Android test distributor.

## Tracking one conversation

Open Conversation details from the main header or the Bot's menu. Choose Track progress, then confirm. Add the Roamie widget through the system launcher. One installation can follow one conversation for up to eight hours. Switching replaces the old entry. Stop tracking also works offline and leaves remote work running. For a different recipient, the switch confirmation also offers to stop the previous selection.

- The [Android widget](targets/android/widgets) and [WidgetKit extension](targets/ios/live-activity-widget) show the last observation time. Only the private app binds that record to a pairing and recipient. Without a selection the widget launches Roamie normally.
- A confirmed active run can also appear as a silent notification or a Live Activity. The [Android notification permission](https://developer.android.com/develop/ui/views/notifications/notification-permission) and [Live Activity authorization](https://developer.apple.com/documentation/activitykit/activityauthorizationinfo) are independent of remote enrollment. The widget remains available when either is denied.
- A two-minute freshness window bounds the active label. Android schedules one [inexact, non-waking alarm](https://developer.android.com/develop/background-work/services/alarms/schedule) for the next widget state change. iOS queues a [timeline entry](https://developer.apple.com/documentation/widgetkit/timelineprovider) and uses a [stale date](https://developer.apple.com/documentation/activitykit/activitycontent/staledate) for the Live Activity. The system can delay a visual update. The app always validates a tap against current storage and server access.
- To check the distinction, follow a Bot, background Roamie, terminate its process and tap the widget. Verify that the same Bot opens. Repeat with the launcher icon and verify main chat. Replace or remove the selection and try a retained link. A failed verification must not redirect the user to an unrelated conversation.

[Android](modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/PrivateMedia.kt) and [iOS](modules/roamie-core-bridge/ios/Media/PrivateMedia.swift) keep plaintext working copies separate from drafts and the media cache. The [native file policy](../ffi/README.md#streamed-files) applies before handing an original to another app. A sweep on foreground, cache clearing or pairing removal skips in-flight files. Quick Look and the iOS share sheet retain the [original](modules/roamie-core-bridge/ios/Media/OriginalFile.swift) through dismissal. iOS also removes abandoned originals on cold start. [Image I/O](modules/roamie-core-bridge/ios/Media/PhotoDecoder.swift) decodes an oriented frame before the UI receives it.

## Native dependencies

Use Node 22.13 or newer within the [supported versions](package.json) and run `npm ci`. Both platforms use the template shipped in the locked Expo package. The [build dependency checks](tests/unit/buildDependencies.test.mjs) compare the React and React Native versions in that template, Expo's catalog and the installed project. After an SDK upgrade, regenerate both native projects in a clean checkout and repeat the device tests. Preserve work outside the generated directories.

- Keep React Native, Gesture Handler, Reanimated and Worklets on compatible versions. [Expo SDK 57](https://expo.dev/changelog/sdk-57) describes a Hermes memory regression in the previous combination. Compare cold starts with the same pairing, conversation, theme and idle interval when changing these packages.
- Import [Lucide](https://lucide.dev/guide/react-native) icons from individual `lucide-react-native/icons/<name>` paths. A root import is for types only. The avatar, icon and local speech-detection notices are available offline in device preferences. This keeps the native bundle independent of the rest of the icon catalog.
- Two [version-specific overrides](package.json) apply the [minimatch](https://github.com/advisories/GHSA-c859-jr93-m5j4) and [css-what](https://github.com/advisories/GHSA-4x64-245j-54h4) fixes to Expo fingerprinting and SVG selection. Check `npm ls minimatch css-what` and `npm audit` when updating the parent packages. Retire each override once its parent resolves a patched version directly. Keep the offline behavior tests while the overrides apply.

## Android reference

Use Java 17, SDK 36 and NDK 27.1.12297006. The native script resolves Android tooling from the user environment. The [build settings](plugins/android-build.json) supply the same minimum API and architectures to Cargo, Gradle and APK verification. Run these commands from this directory.

```sh
npm ci
npm run ffi:build -- android
npm run generate -- --platform android
npm run verify:mobile
cd android
./gradlew :roamie-core-bridge:testDebugUnitTest :roamie-native-audio:testDebugUnitTest :app:assembleDebug
```

`npm run verify:mobile` runs TypeScript, UI boundaries, lint, unit tests and the pixel check against the brand master. The pixel check uses `uv` with Pillow and NumPy.

Use `adb reverse tcp:8081 tcp:8081` for a localhost Metro session. Only the debug build adds localhost and the emulator host alias to Android's cleartext network policy. To run without a JS server, assemble a release variant with an embedded bundle. The local development signature is unsuitable for distribution.

Run the [location callback](modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/PhoneLocationTest.kt) and [offline startup](modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/RuntimeStartupTest.kt) tests on API 26 and a current Android image. The location test verifies monotonic elapsed-time freshness (including whole-second UTC GPS timestamps on Android 8), provider prioritization and coarse cache-window reuse. The startup test creates an unpaired home using the real generated Kotlin bindings, the device vault and a separate test application's storage. A second case interrupts callback registration, checks that the partial worker and callback were retired, then opens the same home again. From this directory, select a disposable emulator after generating the project.

```sh
serial=emulator-5554
(cd android && ./gradlew :roamie-core-bridge:assembleDebugAndroidTest)
adb -s "$serial" install -r modules/roamie-core-bridge/android/build/outputs/apk/androidTest/debug/roamie-core-bridge-debug-androidTest.apk
adb -s "$serial" shell am instrument -w -e class dev.omachine.roamie.bridge.PhoneLocationTest,dev.omachine.roamie.bridge.RuntimeStartupTest dev.omachine.roamie.bridge.test/androidx.test.runner.AndroidJUnitRunner
```

Run the [native photo tests](modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/PhotoPreviewTest.kt) with the same test APK on the oldest supported Android version and a current version. They use synthetic images and [encoded stills](../../../crates/raster/tests/unit/stills.rs) to check camera type correction, draft thumbnails, orientation, compatibility decoding, original bytes, invalid inputs, size limits and external save grants.

```sh
adb -s "$serial" shell am instrument -w -e class dev.omachine.roamie.bridge.PhotoPreviewTest dev.omachine.roamie.bridge.test/androidx.test.runner.AndroidJUnitRunner
```

The optional [live speech check](tests/e2e/android_speech.py) uses the same test APK. Point `om` at a disposable OMS with a single Speech service. Reverse its port and pipe a short-lived full-plane invitation to the runner. Keep production credentials, invitations and recordings out of test assets.

Run the [local voice benchmark](../scripts/voice/README.md) without a machine or provider credentials. For the live probe, use `--preview-only` to check the selected voice, audio format and unchanged revision with synthesis alone. Use `--long-turn` to feed at least 62 seconds of repeated bilingual previews and time recognition through outbox admission. This test requires `recognize_part` and consumes provider quota. Each invocation needs its own disposable invitation.

Omit both flags to test the complete conversation with a bilingual voice, recognition and a working model. The two fixed preview phrases and a synthetic turn use provider quota. The full runner requires both recognition passes and separate timings from the speech end signal to recognition, transcript to committed reply, and reply to the first output meter. It measures the detection interval separately from the local stop after detection. A meter does not measure physical sound. Use the same fixed reply when comparing negotiated and whole-part services. A skipped test cannot satisfy it.

```sh
adb -s "$serial" reverse tcp:49372 tcp:49372
om --json pair create --planes full --ttl-secs 90 --label 'Speech check' |
  python3 -c 'import json,sys; print(json.load(sys.stdin)["uri"])' |
  python3 tests/e2e/android_speech.py --serial "$serial"
```

On an unlocked emulator with the bridge test APK installed, run the [task restoration and permission tests](modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/ConversationTaskTest.kt).

```sh
adb -s "$serial" shell am instrument -w -e class dev.omachine.roamie.bridge.ConversationTaskTest dev.omachine.roamie.bridge.test/androidx.test.runner.AndroidJUnitRunner
```

The [audio lifetime checks](modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/AudioLifetimeTest.kt) interrupt real playback, hold a recording callback beyond the close deadline, cancel during permission and device preparation, and stall a route observer during hangup. The [playback checks](modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/CallPlaybackTest.kt) feed the Rust detector a short recorded word, clicks and silence. They delay UI observations through player creation and check system output, drain and cancellation. Run these tests on a muted emulator without accessories. Grant permission to the test APK separately from the app.

```sh
adb -s "$serial" emu avd hostmicoff
adb -s "$serial" shell pm grant dev.omachine.roamie.bridge.test android.permission.RECORD_AUDIO
adb -s "$serial" shell am instrument -w -e isolatedAudio 1 -e class dev.omachine.roamie.bridge.CallPlaybackTest,dev.omachine.roamie.bridge.AudioLifetimeTest dev.omachine.roamie.bridge.test/androidx.test.runner.AndroidJUnitRunner
adb -s "$serial" shell pm revoke dev.omachine.roamie.bridge.test android.permission.RECORD_AUDIO
```

[Android device routing](modules/roamie-native-audio/android/src/main/java/dev/omachine/roamie/audio/AudioRoutes.kt) serializes device queries outside the UI and microphone threads. The player checks the [routed device](https://developer.android.com/reference/android/media/AudioTrack#getRoutedDevice()) after starting the track and before submitting speech. The selected communication device can differ from the active output. [Device callbacks](https://developer.android.com/develop/connectivity/bluetooth/ble-audio/audio-manager) signal a refresh. Android also queries the current route when clearing it. Keep reads and changes serialized, and publish the result outside that lock. On the installed app, end a call while the speaker is still being selected. Verify that the conversation returns promptly and microphone access stays off. Repeat with a wired headset and Bluetooth on physical hardware.

For an installed call on a disposable emulator, use a local OMS with a known spoken reply. Keep the host microphone off. Feed one continuous track through the emulator's authenticated `injectAudio` and compare `streamAudio` with the expected samples. Start with room noise, then a phrase. During the reply, try a brief vocal fragment and keyboard clicks. The same reply should finish without another recognition request. Repeat with a spoken correction. Require a cutoff of the old output, one new recognition and a complete next reply. Keep the connection and the microphone open throughout. After hangup, open the diagnostic summary, cancel and open it again. Verify that the same trace is available after a reconnect and that a second pairing sees no call events.

Check the input level again after four seconds before judging missed speech. On Android Emulator 37.3.10 with the API 36 arm64 image, the injected signal sometimes became silent when touch sound output entered standby. Disabling touch sounds on the disposable device restored the signal. Keep this adjustment in the test setup. If the emulator audio driver reports sustained `pcm_readi` errors during an utterance, recheck the input path and repeat that case. A virtual audio stream cannot verify physical speaker volume or room echo.

The same test APK can exercise the installed application. Use a muted Android emulator (`adb -s "$serial" emu avd hostmicoff`) with a disposable full pairing and Speech enabled. Grant microphone permission and open the main conversation with an empty composer. If you granted permission externally while the app was active, return to Home and resume Roamie to refresh its permission state. The tests exercise hangup during startup, the first input frame, mute and unmute, collapsing and restoring the call, Android cancellation, slide to cancel, tap to record and disabled send on silence. They verify microphone release on Home during a call and on a direct switch to Overview during a manual recording. Neither may reopen on return. These checks read AppOps or the emulator's audio input count on Oreo. No message is sent. Add `-e recordingLimit 1` to wait for the manual recording countdown and limit.

```sh
adb -s "$serial" shell am instrument -w -e class dev.omachine.roamie.bridge.RecordingGesturesTest -e recordingGestures 1 dev.omachine.roamie.bridge.test/androidx.test.runner.AndroidJUnitRunner
```

Use the [keyboard focus check](modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/KeyboardFocusTest.kt) on a disposable emulator with the main chat open. Tap blank space to enter touch mode. The probe uses Tab to focus the menu and compares the button face and all four corners with their initial colors in memory. It then opens the drawer, checks five Tab stops for hidden targets and closes it with Back.

```sh
adb -s "$serial" shell am instrument -w -e class dev.omachine.roamie.bridge.KeyboardFocusTest -e keyboardFocus 1 dev.omachine.roamie.bridge.test/androidx.test.runner.AndroidJUnitRunner
```

On a disposable emulator, open a short main conversation with a single assistant reply that starts directly with a numbered list. Use three sentences of at least 30 characters each on separate lines beginning with `1. `, `2. ` and `3. `. Leave the list fully visible and dismiss the keyboard. The [layout test](modules/roamie-core-bridge/android/tests/instrumentation/dev/omachine/roamie/bridge/ReplyLayoutTest.kt) checks both the reading width and the presence of visible text past the numbers. It discards the screenshot in memory. Repeat in both appearances and at 320 dp with 150% text.

```sh
adb -s "$serial" shell am instrument -w -e class dev.omachine.roamie.bridge.ReplyLayoutTest -e listReply 1 dev.omachine.roamie.bridge.test/androidx.test.runner.AndroidJUnitRunner
```

### Standalone Android verification

Run `npm run build:apk` here from a POSIX shell with Java 17, Node 22 and `ANDROID_HOME` set. This command finishes both Rust libraries and the matching UniFFI bindings before generating the Android project, assembling the release variant and verifying the APK. The [Android build settings](plugins/android-build.json) keep Expo and cargo-ndk on the same supported architectures. Set `OMACHINE_ROAMIE_ANDROID_ABI` to one supported ABI (for example `arm64-v8a`) to scope `ffi:build`, Expo `buildArchs` and `verify:apk` to a single-ABI release APK. The same file defines the minimum Android version, required permissions and [permission exclusions](https://docs.expo.dev/guides/permissions/). Override the NDK location with `ANDROID_NDK_HOME` if necessary.

If Gradle reports Java heap exhaustion in `packageRelease` after the native build, retry the packaging step with a larger per-build heap on a machine with sufficient memory.

```sh
(cd android && NODE_ENV=production ./gradlew --no-daemon --max-workers=4 \
  '-Dorg.gradle.jvmargs=-Xmx4096m -XX:MaxMetaspaceSize=512m' :app:assembleRelease)
npm run verify:apk
```

[APK verification](../scripts/verify-android-apk.mjs) checks the package, build variant, minimum API, merged permissions, launcher and notification densities, both splash appearances, APK signature, bundled release JS, exact ABI set and [16 KB alignment](https://developer.android.com/guide/practices/page-sizes). The [permission check](../scripts/android-permissions.mjs) compares both requested and declared permissions to the app baseline and the same provider catalog Gradle built. A debug overlay is restricted to debug packages. Rebuild the catalog with the intended distribution before checking an external APK. The Rust library in each ABI must equal the current native output byte for byte, allowing the NDK strip step. Release builds must exclude the developer overlay and legacy broad storage permissions. Debug builds can use the developer overlay. Rebuild native artifacts after changing Rust. Comparing an APK to an old native directory alone cannot detect source changes. This check does not validate a store signing identity. To inspect a single-ABI development build, use `npm run verify:apk -- --debug --abi arm64-v8a`.

On a disposable, unpaired emulator, run `python3 tests/e2e/android_welcome.py --serial emulator-5554`. The [welcome test](tests/e2e/android_welcome.py) changes language and appearance, restarts the app, rejects a share, then opens an invalid link from settings. It restores both choices on success. Repeat at 320 dp with 150% text and on a current image. Record a cold start with the app in dark mode and the system in light mode. Check for a light flash and verify that selecting the system setting again clears the override on the next launch.

The [installed conversation test](tests/e2e/android_conversation.py) requires a fresh, unpaired emulator with English or Simplified Chinese selected. Use an isolated OMS with a working model and an idle test Bot whose recent history includes a visible or recently completed activity. Replace the example serial, port, independently verified machine ID and Bot name below. The script uses real model calls, sends synthetic messages, uses up to 24 half-screen swipes to search recent Bot activity, opens the activity sheet, checks the reading position on dismissal, sends one follow-up and verifies a launcher cold start from the Bot screen. If the first visible tool has a translated label, it taps the step to check the original name. Add `--require-tool-names` for a fixture with a known tool in view. The test leaves data intact. It fails if the model does not return the requested text. Pass `--artifacts NEW_DIRECTORY` only for synthetic data to retain screenshots.

```sh
serial=emulator-5554
adb -s "$serial" install -r android/app/build/outputs/apk/release/app-release.apk
adb -s "$serial" reverse tcp:49372 tcp:49372
om --json pair create --planes full --ttl-secs 200 --label 'Emulator check' |
  python3 -c 'import json,sys; print(json.load(sys.stdin)["uri"])' |
  python3 tests/e2e/android_conversation.py --serial "$serial" --machine-id "$machine_id" --bot Atlas
```

Run the [library test](tests/e2e/android_library.py) with an empty main draft and a uniquely named ASCII document in the current conversation. Choose a document outside the first library page but still inside the loaded chat history. The test checks the actual row bounds after source navigation and removes its selection without sending.

```sh
python3 tests/e2e/android_library.py --serial "$serial" --machine "$machine" --document Travel-note-44.txt
```

To exercise a long album, start at the empty main draft with 37–100 photos in the paired history. Supply the first and last filenames in newest-first order and the exact count. This mode swipes once, pages through a second batch and verifies the last image and draft. It removes the attachment without sending. Run against a throttled test server to exercise late photo loads.

```sh
python3 tests/e2e/android_library.py --serial "$serial" --machine "$machine" --album Study-1.png Study-42.png 42
```

The [reconnection test](tests/e2e/android_viewer_reconnect.py) uses a dedicated portrait emulator with Wi-Fi enabled and airplane mode off. Display a synthetic, strongly colored photo in a multi-photo album with the controls and matching thumbnail visible. The test records the screen, briefly disables and restores networking, then uses FFmpeg to check every recorded frame for loss of color in the photo and selected thumbnail. Use a new private directory and synthetic content only.

```sh
python3 tests/e2e/android_viewer_reconnect.py --serial "$serial" --photo Study-6.png --artifacts "$capture_directory"
```

Run the [gesture test](tests/e2e/android_chat_gestures.py) from a paired, portrait emulator with a synthetic conversation and an empty draft. Keep a short left-aligned answer and a small PNG or JPEG in view. Start with an empty media cache to check loading without scrolling. Pass the machine display name, exact answer and image filename. It checks cancellation, reply, focus after Back, both message menus, Tab inside the viewer and its nested actions, a photo quote, attachments, profile and return navigation. With a docked keyboard it also checks that replying reopens the keyboard after Back. A floating handwriting toolbar does not occupy the bottom inset. It does not submit a message. Supply a new private artifact directory to retain screenshots.

```sh
python3 tests/e2e/android_chat_gestures.py --serial "$serial" --machine "$display_name" \
  --message "$short_answer" --photo "$image_filename" --artifacts "$capture_directory"
```

Use the [display scale test](tests/e2e/android_display_scale.py) on a dedicated emulator at default text size. Open a synthetic Bot with a short message in view and a saved text draft. It changes the system font scale, checks the visible text and draft, restores the original setting and cold starts the app.

```sh
python3 -B tests/e2e/android_display_scale.py --serial "$serial" \
  --bot Atlas --message 'What should I bring?' --draft 'Proofnote26'
```

Run the [overlay navigation test](tests/e2e/android_overlay_routes.py) from an empty composer on a paired emulator with management access. It interrupts attachments, recording controls and Bot creation with a system share and an invalid link. It checks Back navigation and form retention without submitting anything.

```sh
python3 tests/e2e/android_overlay_routes.py --serial "$serial"
```

For the [closed draft test](tests/e2e/android_closed_bot_draft.py), open an empty disposable Bot, attach one synthetic photo without sending it and close the Bot from a second client. The test previews the attachment and cancels the discard prompt. The selection remains available.

```sh
python3 tests/e2e/android_closed_bot_draft.py --serial "$serial" --bot Atlas --photo "$image_filename"
```

Run the [Bot attachment test](tests/e2e/android_bot_attachments.py) with a paired test machine. Open an idle Bot from its directory and select a synthetic photo with no accompanying text. The test cancels a system share, checks both Back actions, then sends the photo and immediately leaves. It verifies the picture and the matching reply after reopening the Bot.

```sh
python3 tests/e2e/android_bot_attachments.py --serial "$serial" --bot "$bot_name" \
  --photo "$image_filename" --artifacts "$capture_directory"
```

Run the [history test](tests/e2e/android_conversation_history.py) in a paired main or Bot conversation. Prepare short, uniquely labeled messages with exactly one more page of history. Start at the newest message with the keyboard closed. Supply the first visible message at the top of the initial page and the latest reply. The test checks the shallow drag, anchor position across the last page, size of the floating arrow and return to the live tail. It sends nothing.

```sh
python3 -B tests/e2e/android_conversation_history.py --serial "$serial" \
  --anchor 'River 025' --latest 'River 223'
```

Run the [read-only channel test](tests/e2e/android_channels.py) from the paired main screen in portrait. Use a second source with 51–100 short, unique synthetic messages. Its last message should quote the first. Supply that source, the first text in the newest 50 messages and the quoted text. The test reaches the scroll limit even when only part of the paging button is visible. It checks the missing reference, reading position during pagination, resolved quote and both return paths.

```sh
python3 -B tests/e2e/android_channels.py --serial "$serial" \
  --source cli:walks --anchor 'Walk 07' --quote 'Walk 01'
```

### Apple build

Use a Mac with full Xcode, the iPhone SDK, Swift 6, CocoaPods and the [Rust Apple targets](../ffi/README.md#apple). From this directory, run the following on a fresh generated tree.

```sh
npm ci
npm run ffi:build -- ios
npm run generate -- --platform ios
(cd ios && pod install)
npm run ios
```

The [config plugin](plugins/ios/index.cjs) registers the local binary pod, installs the early application delegate, embeds extensions, adds both permission locales and declares [required API reasons](https://developer.apple.com/documentation/bundleresources/app-privacy-configuration/nsprivacyaccessedapitypes/nsprivacyaccessedapitypereasons). Never store customizations in the generated `ios` or `android` tree.

Use a signing team with the app and extension identifiers, the Roamie App Group and, for APNs builds, the matching push entitlement. See the [distribution settings](modules/roamie-native-notifications/README.md). Supply only client configuration in the build. Review actual entitlements, privacy reports and provider settings in the archive before distribution.

### iOS sharing and pairing

The signed app and share extension need the same App Group. The extension saves a bounded local selection for review. Open Roamie within 15 minutes, select the intended recipient, then confirm. Each transfer moves through private writing, ready and claimed directories. Stale files are pruned on the next access. Only the app can redeem an invitation or send a message. Camera and pasteboard access require a user gesture. Each confirmation refers to one preview ID. A newer link waits for dismissal or completion of the open preview.

### Apple notification path

The containing app owns APNs registration and the pairing vault. The [service extension](targets/ios/notification-service/NotificationService.swift) only selects generic local text and retains one well-formed opaque hint. It cannot access the pairing credentials. The app delegate installs [the notification delegate before launch completes](https://developer.apple.com/documentation/usernotifications/unusernotificationcenter/delegate). Only the user-selected action queues an entry. The native client verifies it against the original encrypted installation and the paired machine.

An address requires system permission and [consent for a trusted relay](modules/roamie-native-notifications/README.md). Losing permission, a stale choice, a failed proof or a disabled channel cannot be shown as a confirmed registration. APNs device tokens go to the enrollment operation, never the JavaScript layer or preferences. The [relay](../../push-relay/README.md) must use the same application ID and APNs environment. No silent push or background microphone is requested.

Run `npm test` to compare the Expo declarations with [the TypeScript bridge](src/bridge/client.ts), including argument order, nullability, names and event channels. The checks do not validate SDK linking or provider delivery.

### Swift host checks

Run `node scripts/test-ios-host.mjs` from `apps/roamie` on a Mac with Swift 6 and the Mac Catalyst SDK. This builds the current bindings, converts synthetic audio at five rates with AVFAudio, exercises the Swift runtime, one-shot sharing, progress expiry and streamed media with temporary storage, then checks platform APIs against the installed SDK. It never opens the computer's microphone.

The [Swift audio probe](tests/apple/AudioProbe.swift) delays main-queue callbacks, exercises the route controller against simulated ports and renders audio through an offline AVAudioEngine. It checks the sample cursor across a stop and restart, stalled output, hangup and late callbacks. On an iPhone, verify the [active output ports](https://developer.apple.com/documentation/avfaudio/avaudiosession/currentroute) during playback, including headphones paired with the built-in microphone. Switch between Bluetooth and the built-in devices while playing, including an input sample-rate change. Check the automatic route after clearing an explicit speaker override. Repeat removal while muted and during playback. Verify that no private reply continues through the speaker.

For live tests, pipe short-lived invitations from an isolated OMS directly to the same command. Never pass invitations in argv or write them to the repository. The test process consumes one URL per line.

| Option | Required input | Observable result |
| --- | --- | --- |
| `--pairing-stdin runtime` | Full and Data-only links, in that order | Restore the selected pairing and its private draft after restarting. With an existing Bot, a delayed leave cannot close a newer observation. |
| `--pairing-stdin voice` | One full link with Speech and a working model | Stop a pending voice preview from its own screen. Try a late stop during a synthetic two-turn conversation using provider quota. End an interruption before the new operation arrives. Deliver a late playback completion, mute, simulate device loss, then read a reply without recording. |

The live voice probe substitutes the audio device only. Validate actual microphone access, routing, speaker echo, permissions and system interruption on physical phones. A Catalyst API check does not build or sign an iPhone app.

## Where changes belong

| Directory | Owns | Can use |
| --- | --- | --- |
| `src/app` | Composition and application lifecycle | Navigation, bridge and presentation |
| `src/navigation` | Destinations, return behavior and feature composition | Features, bridge and presentation |
| `src/features/<area>` | A screen and its transient state | Own feature, bridge, avatar, design and translations |
| `src/avatar` | Luce rendering | Display inputs and presentation |
| `src/design` and `src/i18n` | Reusable controls, tokens and language resources | Platform presentation APIs and local utilities |
| `src/bridge` | Typed actions and current view data | Native modules and pure types |
| `modules` and `targets` | Device capabilities, OS entries, work while JS is absent | Platform APIs and generated native bindings |

The retained main conversation owns the active editor and one message lookup at a time. The navigator can call its attach and locate actions on the current pairing. Leaving the conversation cancels a lookup. New arrivals update the target index without extending the scroll attempts. [Staged uploads](src/features/chat/messages/StagedAttachment.tsx) own their outbox retry. [File presentation](src/media/fileType.ts) distinguishes photo membership from decoding support. The navigator grants automatic thumbnail access, lists supply visible rows and the tile checks route and overlay visibility before scheduling.

The [conversation screen](src/features/chat/ChatScreen.tsx) uses the shared media components and four chat directories. [Timeline](src/features/chat/timeline/conversation.ts) projects history and delivery observations. [Media](src/media/PhotoViewer.tsx) owns preview and file actions across features. The viewer keeps a bounded set of surfaces mounted by session, file and position. Swiping moves the viewport while a selected image loads over its cached preview. [Messages](src/features/chat/messages/MessageBody.tsx) renders parts and gestures. [Composer](src/features/chat/composer/Composer.tsx) owns editing and capture controls. [Progress](src/features/chat/progress/TurnDetails.tsx) explains work and the scope of a stop request. Timeline and media are independent. Messages can use both. Composer and progress can consume messages. The [design check](../scripts/verify-ui.mjs) enforces the import directions.

Run `npm run lint:design` when adding a page. The check follows local imports, re-exports, dynamic imports with literal paths, and type references. It rejects cycles, cross-feature shortcuts and direct use of native controls in features. Use the shared primitives, tokens and message catalog. Exercise new layouts with the keyboard open, large text and both languages.

### Native lifecycle checks

Use the same interruption on both platforms when changing a bridge operation.

| Exercise | Android | iOS | Expected behavior |
| --- | --- | --- | --- |
| Cover the app during capture | [WindowPresence](modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/WindowPresence.kt) | [DeviceLifecycle](modules/roamie-core-bridge/ios/System/DeviceLifecycle.swift) | Conceal the screen and stop capture. Regaining focus alone cannot reopen the microphone. |
| Exit while a voice sample loads | [VoiceCoordinator](modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/VoiceCoordinator.kt) | [VoiceCoordinator](modules/roamie-core-bridge/ios/Voice/VoiceCoordinator.swift) | Show Stop as soon as the request starts. Only the screen that requested the sample can stop it. A delayed cleanup leaves newer audio alone. |
| Leave a Bot while loading history and reopen it | [BotFocus](modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/BotFocus.kt) | [BotFocus](modules/roamie-core-bridge/ios/Runtime/BotFocus.swift) | A late page or dismissal cannot replace or close the new view. |
| Dismiss a download or leave after sending a file | [MediaTransfer](modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/MediaTransfer.kt) | [MediaStreams](modules/roamie-core-bridge/ios/Media/MediaStreams.swift) | Cancel an unwanted read. Let confirmed delivery finish. |
| Close a host during startup | [RuntimeHost](modules/roamie-core-bridge/android/src/main/java/dev/omachine/roamie/bridge/RuntimeHost.kt) | [RuntimeHost](modules/roamie-core-bridge/ios/Runtime/RuntimeHost.swift) | Dispose of late resources and detach observers before reopening. |

Keep platform scene and process state separate. A foreground view releases its own observers on exit. Only the native runtime owns the transport. See the [binding guide](../ffi/README.md) for command ownership, callbacks and cancellation.
