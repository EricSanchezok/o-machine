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

class XiaomiReceiver : PushMessageReceiver() {
    override fun onReceiveRegisterResult(context: Context, command: MiPushCommandMessage) {
        if (command.command != MiPushClient.COMMAND_REGISTER) return
        // This receiver is exported. The callback alone cannot supply a new
        // address or invalidate an existing registration on this installation.
        val local = MiPushClient.getRegId(context)
        if (command.resultCode != 0L) {
            if (local.isNullOrBlank()) PlatformEvents.report(context, "xiaomi", PlatformEvents.FAILED)
            return
        }
        if (local.isNullOrBlank() || command.commandArguments?.firstOrNull() != local) return
        PlatformEvents.address(context, "xiaomi", local)
    }

    override fun onReceivePassThroughMessage(context: Context, message: MiPushMessage) {
        PlatformEvents.report(context, "xiaomi", PlatformEvents.HINT, value = message.content)
    }

    // A notification using extra.intent_uri opens the native tap Activity directly.
    override fun onNotificationMessageClicked(context: Context, message: MiPushMessage) {
        PlatformEvents.report(context, "xiaomi", PlatformEvents.OPEN, value = message.content)
    }
}
