// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import android.content.Context
import com.hihonor.push.sdk.HonorMessageService
import com.hihonor.push.sdk.HonorPushCallback
import com.hihonor.push.sdk.HonorPushClient
import com.hihonor.push.sdk.HonorPushDataMsg
import org.json.JSONObject

internal class HonorTransport : PlatformTransport {
    override val id = "honor"

    override fun restore(context: Context) {
        HonorPushClient.getInstance().init(context, false)
    }

    override fun register(context: Context): Boolean {
        val client = HonorPushClient.getInstance()
        if (!client.checkSupportHonorPush(context)) return false
        restore(context)
        client.getPushToken(object : HonorPushCallback<String> {
            override fun onSuccess(token: String?) = PlatformEvents.address(context, id, token)
            override fun onFailure(code: Int, detail: String?) {
                PlatformEvents.report(context, id, PlatformEvents.FAILED)
            }
        })
        return true
    }

    override fun unregister(context: Context) {
        restore(context)
        HonorPushClient.getInstance().deletePushToken(object : HonorPushCallback<Void> {
            override fun onSuccess(result: Void?) = Unit
            override fun onFailure(code: Int, detail: String?) = Unit
        })
    }
}

class HonorService : HonorMessageService() {
    override fun onNewToken(token: String?) = PlatformEvents.address(this, "honor", token)

    override fun onMessageReceived(message: HonorPushDataMsg?) {
        val data = message?.data?.takeIf { it.length <= 4096 } ?: return
        val hint = runCatching { JSONObject(data).optString("roamie_hint") }.getOrNull()
        PlatformEvents.report(this, "honor", PlatformEvents.HINT, value = hint)
    }
}
