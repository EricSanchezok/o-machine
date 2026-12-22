# Notification distributions

Roamie requests notification permission on first use when the build has a supported system channel. A fresh grant enables an unambiguous trusted route for the first pairing during onboarding. The offer to activate automatically expires after 30 minutes or on process exit. Existing system permission, multiple choices and independent distributors require an in-app choice. The main conversation offers setup and retry. Dismiss the offer for three days or turn off this pairing in Settings → Notifications. An SDK has 30 seconds to obtain a device address. Reopening the app checks the original deadline even when the original process was killed. A delivery proof can complete automatically in the foreground or through a tap. If none arrives, retry after 45 seconds. A retry replaces the pending proof and keeps any verified route during rotation. The default app ships without a provider project or a production relay. Users can continue chatting in the foreground. A trusted build and a matching [relay deployment](../../../../push-relay/README.md) enable delivery. The [broker](../../../../../extensions/push/README.md) decides when a given installation can receive an alert.

A blocked system permission opens the notification controls for the app. If only the Android activity channel is blocked, the same action opens that channel directly. Restoring system access keeps an existing verified registration. Verification has its own localized tap instruction. Ordinary alerts stay generic.

## Build inputs

Put only **mobile client identifiers** in the ignored `mobile/notification-distribution.local.json` before native prebuild. The following example shows the supported keys. Replace example values and omit unused platforms. Each relay origin must be exact HTTPS without a path, credentials or trailing slash. Configure the same origin in the machine's Push extension. Independent builds can use independent self-hosted relays. Keep sender and administration secrets, signing keys, APNs keys and service accounts out of the app. A client identifier can be extracted from a binary.

```json
{
  "relayOrigins": ["https://relay.example"],
  "appleEnvironment": "development",
  "android": {
    "fcm": {"appId": "mobile-app-id", "projectId": "project-id", "senderId": "12345", "apiKey": "public-client-key"},
    "huawei": {"appId": "12345"},
    "honor": {"appId": "12345"},
    "xiaomi": {"appId": "12345", "appKey": "mobile-app-key"},
    "oppo": {"appKey": "mobile-app-key", "clientSecret": "client-sdk-identifier"},
    "vivo": {"appId": "12345", "apiKey": "mobile-api-key"}
  }
}
```

Use the OPPO client AppSecret here. Keep its MasterSecret solely on the relay. Bind each project to the actual application identifier, signing certificate and approved region. Verify category, channel ID, messaging quota and click action on each OEM's platform. Use the same channel ID that is approved for the signed package. Verify consent and data collection disclosures for the selected SDKs. Select `development` or `production` for an APNs-capable provisioning profile and match it on the relay.

The [Expo plugin](../../plugins/notifications/index.cjs) writes the signed origin list, native catalog, SDK-specific declarations and Apple entitlement. Regenerate after every distribution change. Use the [normal mobile build](../../README.md). CI can exercise the synthetic profile from [the plugin tests](../../tests/unit/distribution.test.mjs) without any external account. Only enroll builds with valid identifiers.

## Runtime boundaries

Changing a relay, even to a second origin the build trusts, does not transfer device consent. Refresh Notifications after a configuration change. If the service owner, namespace or trusted origin no longer matches the registration, turn off notifications for this machine, review the new origin and opt in again. This clears previous preferences. Set quiet hours and followed Bots again on the new registration.

- Android includes only the selected [SDK source sets](android/build.gradle). Listing candidates checks manufacturer, package availability and installed distributors without initializing push SDKs. The user can select automatic delivery or a compatible UnifiedPush distributor. The connector shares a distributor across its instances. Changing it requires removing the active subscriptions first.
- The [Mi Push AAR guide](https://dev.mi.com/xiaomihyperos/documentation/detail?pId=1544) requires the application callback receiver to be exported. Only a Xiaomi distribution includes it. [Registration callbacks](android/providers/xiaomi/XiaomiTransport.kt) must match the SDK's local registration ID. A late failure cannot invalidate a known local address. The message path accepts only bounded hints and follows the normal registration and pairing checks.
- Each SDK reports an address, failure or bounded hint to the non-exported receiver. The [host coordinator](../../targets/android/messaging/NotificationCoordinator.kt) checks the original opt-in. It resumes registration after a foreground reconnect. A background callback never activates a pairing. Failure to obtain an address may select another eligible provider. An unknown send result never triggers automatic fan-out.
- The pairing index contains selection and status only. The runtime stores receipts and grants in protected native storage. Stop local registration even if remote revocation cannot be confirmed. An OS-rendered alert can outlive that decision. Its tap must still pass pairing, permission, validity, authority and target checks.
- The app reads registration callbacks and verified routes separately. The UI receives a one-use local request ID. A cold tap can open an archived Bot outside the live roster. A challenge cannot navigate to a conversation. No message text, machine name or Bot identifier belongs in a provider payload.

## Verify a Huawei distribution

Generate Android with a Huawei client profile and install the notification module's debug test APK. The [SDK tests](android/tests/providers/huawei/HuaweiDeliveryTest.kt) exercise Push Kit data decoding and the Android tap URI for both types of alert without contacting HMS.

```sh
adb -s "$serial" shell am instrument -w -e class dev.omachine.roamie.notifications.HuaweiDeliveryTest dev.omachine.roamie.notifications.test/androidx.test.runner.AndroidJUnitRunner
```

On a signed build with a matching Huawei project, check actual receipt on a Huawei phone. Grant permission at first use, pair a machine with one trusted broker and stay in the conversation. Check for automatic verification. Repeat with the app in the background and tap the verification prompt. Then receive an ordinary alert, tap it after process eviction and verify the highlighted message. Record the outcome of each step without retaining push addresses or hints. A healthy relay and a successful provider submission alone do not establish receipt.

## References and redistribution

| Client | API and distribution |
| --- | --- |
| FCM | [Registration and migration](https://firebase.google.com/docs/cloud-messaging/migrate/tokens-to-fids), [callback](https://firebase.google.com/docs/reference/android/com/google/firebase/messaging/FirebaseMessagingService). Use installation IDs with the updated relay. |
| Huawei | [Push Kit](https://developer.huawei.com/consumer/en/doc/HMS-Guides/push-basic-capability/) and [AppGallery Connect options](https://developer.huawei.com/consumer/en/doc/appgallery-connect-references/agccore-android-overview-0000001116226463/). |
| HONOR | [Client service](https://developer.honor.com/en/doc/guides/101100) and [version history](https://developer.honor.com/cn/docs/11002/guides/version-history). |
| Xiaomi | [Mi Push AAR guide](https://dev.mi.com/xiaomihyperos/documentation/detail?pId=1544). |
| OPPO | [HeyTap callbacks](https://open.oppomobile.com/bbs/forum.php?mod=viewthread&tid=1918). The compiled contract comes from the pinned Android SDK. |
| vivo | The compiled contract comes from the pinned SDK's `OpenClientPushMessageReceiver`, `PushClient` and `IPushQueryActionListener`. See the [vivo console](https://dev.vivo.com.cn/). |
| UnifiedPush | [Connector implementations](https://unifiedpush.org/developers/implementations/) and [Android connector](https://github.com/UnifiedPush/android-connector). Encrypted Web Push only. |

Firebase, Huawei and HONOR use their respective Maven repositories. Xiaomi, OPPO and vivo use vendor libraries repackaged under `com.umeng.umsdk` on Maven Central. No Umeng router or analytics SDK is selected. Confirm provenance, licensing and approved SDK versions with each vendor before redistribution. Versions are pinned in Gradle. A successful joint build does not establish any vendor's ability to deliver.

## Check Xiaomi registration callbacks

The [registration tests](android/tests/providers/xiaomi/XiaomiRegistrationTest.kt) use the pinned SDK on Android. They compare the callback against the local registration and cover a late failure after success. They do not contact Xiaomi. Generate the Android project with Xiaomi selected, set `ANDROID_SERIAL` to a disposable emulator and run from `mobile`.

```sh
(cd android && ./gradlew :roamie-native-notifications:assembleDebugAndroidTest)
adb install -r -t modules/roamie-native-notifications/android/build/outputs/apk/androidTest/debug/roamie-native-notifications-debug-androidTest.apk
adb shell am instrument -w -e class dev.omachine.roamie.notifications.XiaomiRegistrationTest dev.omachine.roamie.notifications.test/androidx.test.runner.AndroidJUnitRunner
```

## Reproduce the loopback delivery test

Use disposable API 36 AVDs, a test machine, a debug build with an empty distribution and an isolated relay. The relay must allow the distributor origin `http://127.0.0.1:49374` in its UnifiedPush route. Set the machine's Push instance to `http://127.0.0.1:49373` or the independent test relay on port 49375. Only debug builds with no signed origins accept these two relay addresses.

From `mobile/android` run `./gradlew :roamie-native-notifications:assembleDebugAndroidTest`. Install the separate distributor test APK with `adb install -r -t`. For each emulator set `ANDROID_SERIAL` to its serial number. Run the following setup on the host, including an additional reverse for the test OMS port.

```sh
for port in 49373 49374 49375
do
  adb reverse tcp:"$port" tcp:"$port"
done
```

From `mobile` start `python3 tests/e2e/unified_push_distributor.py emulator-5554 emulator-5556` using your actual serials. The fixture accepts only encrypted submissions on loopback and delivers them to the separate test APK. Select that distributor on both phones. Follow a Bot, background one phone, end its app process with `am kill` and complete a new Bot turn on the other phone. Check generic presentation on the sleeping phone and verify the conversation on tap. Repeat with a new turn inside the one-minute coalescing window. Verify silence, then repeat after the window. Uninstall the test APK and remove the test reverses after the run.
