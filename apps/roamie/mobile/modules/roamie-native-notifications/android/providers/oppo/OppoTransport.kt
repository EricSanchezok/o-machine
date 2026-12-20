// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import android.content.Context
import com.heytap.msp.push.HeytapPushManager
import com.heytap.msp.push.callback.ICallBackResultService

/** OPPO displays notification messages and routes the selected URI itself. */
internal class OppoTransport(
    private val appKey: String,
    private val clientSecret: String,
) : PlatformTransport {
    override val id = "oppo"

    override fun restore(context: Context) {
        HeytapPushManager.init(context, false)
    }

    override fun register(context: Context): Boolean {
        restore(context)
        if (!HeytapPushManager.isSupportPush(context)) return false
        HeytapPushManager.register(context, appKey, clientSecret, Registration(context))
        return true
    }

    override fun unregister(context: Context) {
        restore(context)
        HeytapPushManager.unRegister(context, appKey, clientSecret, null, Registration(context))
    }

    private class Registration(private val context: Context) : ICallBackResultService {
        override fun onRegister(code: Int, token: String?, channel: String?, extra: String?) {
            PlatformEvents.address(context, "oppo", token.takeIf { code == 0 })
        }

        override fun onError(code: Int, message: String?, channel: String?, extra: String?) {
            PlatformEvents.report(context, "oppo", PlatformEvents.FAILED)
        }

        override fun onUnRegister(code: Int, channel: String?, extra: String?) = Unit
        override fun onSetPushTime(code: Int, result: String?) = Unit
        override fun onGetPushStatus(code: Int, status: Int) = Unit
        override fun onGetNotificationStatus(code: Int, status: Int) = Unit
    }
}
