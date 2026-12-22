// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import android.content.Context
import android.content.Intent
import org.json.JSONObject

/** SDK callbacks terminate at a package-scoped, non-exported receiver. No UI broadcast. */
object PlatformEvents {
    const val ACTION = "dev.omachine.roamie.NOTIFICATION_EVENT"
    const val ADDRESS = "address"
    const val HINT = "hint"
    const val FAILED = "failed"
    const val UNREGISTERED = "unregistered"
    const val OPEN = "open"

    internal fun address(context: Context, provider: String, token: String?,
        instance: String? = null, webPush: JSONObject? = null) {
        if (token.isNullOrBlank() || token.length > 4096) {
            report(context, provider, FAILED, instance)
            return
        }
        val address = JSONObject().put("application", context.packageName)
            .put("provider", provider).put("token", token)
        if (provider == "fcm") address.put("fcm_target", "installation_id")
        if (webPush != null) address.put("web_push", webPush)
        report(context, provider, ADDRESS, instance, address.toString())
    }

    internal fun report(
        context: Context,
        provider: String,
        kind: String,
        instance: String? = null,
        value: String? = null,
    ) {
        if (kind == HINT || kind == OPEN) {
            if (!validHint(value)) return
        }
        context.sendBroadcast(Intent(ACTION).setPackage(context.packageName)
            .putExtra("provider", provider).putExtra("kind", kind)
            .putExtra("instance", instance).putExtra("value", value))
    }

    private val format = Regex("(?:c1\\.[A-Za-z0-9_-]{22}\\.[A-Za-z0-9_-]{43}|n1\\.[A-Za-z0-9_-]{22}\\.[A-Za-z0-9_-]{86})")
    fun validHint(value: String?): Boolean = value != null && value.length <= 112 && format.matches(value)
}
