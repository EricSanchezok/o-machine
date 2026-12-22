// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import android.content.Context
import com.xiaomi.mipush.sdk.MiPushClient
import com.xiaomi.mipush.sdk.MiPushCommandMessage
import com.xiaomi.mipush.sdk.MiPushMessage
import com.xiaomi.mipush.sdk.PushMessageReceiver

internal class XiaomiTransport(
    private val appId: String,
    private val appKey: String,
) : PlatformTransport {
    override val id = "xiaomi"

    override fun register(context: Context): Boolean {
        MiPushClient.registerPush(context, appId, appKey)
        // Already registered devices may not receive a second success broadcast.
        val token = MiPushClient.getRegId(context)
        if (!token.isNullOrBlank()) PlatformEvents.address(context, id, token)
        return true
    }

    override fun unregister(context: Context) = MiPushClient.unregisterPush(context)
}

internal enum class XiaomiRegistration { CONFIRMED, FAILED, IGNORED }

// The exported receiver cannot trust a reported ID or let an old failure
// invalidate the address that is currently registered with the SDK.
internal fun MiPushCommandMessage.registrationResult(localId: String?): XiaomiRegistration = when {
    command != MiPushClient.COMMAND_REGISTER -> XiaomiRegistration.IGNORED
    resultCode != 0L && localId.isNullOrBlank() -> XiaomiRegistration.FAILED
    resultCode != 0L || localId.isNullOrBlank() -> XiaomiRegistration.IGNORED
    commandArguments?.firstOrNull() != localId -> XiaomiRegistration.IGNORED
    else -> XiaomiRegistration.CONFIRMED
}

class XiaomiReceiver : PushMessageReceiver() {
    override fun onReceiveRegisterResult(context: Context, command: MiPushCommandMessage) {
        val localId = MiPushClient.getRegId(context)
        when (command.registrationResult(localId)) {
            XiaomiRegistration.CONFIRMED -> PlatformEvents.address(context, "xiaomi", localId)
            XiaomiRegistration.FAILED -> PlatformEvents.report(context, "xiaomi", PlatformEvents.FAILED)
            XiaomiRegistration.IGNORED -> Unit
        }
    }

    override fun onReceivePassThroughMessage(context: Context, message: MiPushMessage) {
        PlatformEvents.report(context, "xiaomi", PlatformEvents.HINT, value = message.content)
    }

    // A notification using extra.intent_uri opens the native tap Activity directly.
    override fun onNotificationMessageClicked(context: Context, message: MiPushMessage) {
        PlatformEvents.report(context, "xiaomi", PlatformEvents.OPEN, value = message.content)
    }
}
