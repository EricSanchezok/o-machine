// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import android.content.Context
import com.huawei.agconnect.AGConnectInstance
import com.huawei.agconnect.AGConnectOptionsBuilder
import com.huawei.hms.aaid.HmsInstanceId
import com.huawei.hms.push.HmsMessageService
import com.huawei.hms.push.RemoteMessage

internal class HuaweiTransport(private val appId: String) : PlatformTransport {
    override val id = "huawei"

    @Synchronized
    override fun restore(context: Context) {
        if (AGConnectInstance.getInstance() == null) {
            AGConnectInstance.initialize(context, AGConnectOptionsBuilder().setAppId(appId))
        }
    }

    override fun register(context: Context): Boolean {
        restore(context)
        // The coordinator invokes registration off the main thread. Older
        // EMUI versions may deliver the token only through onNewToken.
        val token = HmsInstanceId.getInstance(context).getToken(appId, "HCM")
        if (!token.isNullOrBlank()) PlatformEvents.address(context, id, token)
        return true
    }

    override fun unregister(context: Context) {
        restore(context)
        HmsInstanceId.getInstance(context).deleteToken(appId, "HCM")
    }
}

class HuaweiService : HmsMessageService() {
    override fun onNewToken(token: String?) = PlatformEvents.address(this, "huawei", token)

    override fun onTokenError(error: Exception?) {
        PlatformEvents.report(this, "huawei", PlatformEvents.FAILED)
    }

    override fun onMessageReceived(message: RemoteMessage?) {
        PlatformEvents.report(this, "huawei", PlatformEvents.HINT, value = message?.dataOfMap?.get("roamie_hint"))
    }
}
