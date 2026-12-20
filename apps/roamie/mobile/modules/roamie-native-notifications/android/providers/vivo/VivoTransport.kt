// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import android.content.Context
import com.vivo.push.PushClient
import com.vivo.push.PushConfig
import com.vivo.push.listener.IPushQueryActionListener
import com.vivo.push.model.UPSNotificationMessage
import com.vivo.push.model.UnvarnishedMessage
import com.vivo.push.sdk.OpenClientPushMessageReceiver

internal class VivoTransport : PlatformTransport {
    override val id = "vivo"

    override fun restore(context: Context) {
        PushClient.getInstance(context).initialize(PushConfig.Builder().agreePrivacyStatement(true).build())
    }

    override fun register(context: Context): Boolean {
        restore(context)
        val client = PushClient.getInstance(context)
        if (!client.isSupport) return false
        client.turnOnPush { state ->
            if (state != 0) {
                PlatformEvents.report(context, id, PlatformEvents.FAILED)
            } else {
                client.getRegId(object : IPushQueryActionListener {
                    override fun onSuccess(token: String?) = PlatformEvents.address(context, id, token)
                    override fun onFail(error: Int) {
                        PlatformEvents.report(context, id, PlatformEvents.FAILED)
                    }
                })
            }
        }
        return true
    }

    override fun unregister(context: Context) {
        restore(context)
        PushClient.getInstance(context).turnOffPush { }
    }
}

class VivoReceiver : OpenClientPushMessageReceiver() {
    override fun onReceiveRegId(context: Context, token: String?) {
        PlatformEvents.address(context, "vivo", token)
    }

    override fun onNotificationMessageClicked(context: Context, message: UPSNotificationMessage) {
        PlatformEvents.report(context, "vivo", PlatformEvents.OPEN, value = message.params?.get("roamie_hint"))
    }

    override fun onTransmissionMessage(context: Context, message: UnvarnishedMessage) {
        PlatformEvents.report(context, "vivo", PlatformEvents.HINT, value = message.params?.get("roamie_hint"))
    }
}
