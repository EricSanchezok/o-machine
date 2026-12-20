// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import dev.omachine.roamie.notifications.PlatformEvents

/** The launcher never receives platform extras or a raw notification URL. */
class RoamieNotificationActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val hint = if (savedInstanceState == null) runCatching {
            when (intent.action) {
                Intent.ACTION_VIEW -> intent.dataString?.takeIf { it.startsWith(PREFIX) }?.removePrefix(PREFIX)
                OPEN -> intent.getStringExtra("roamie_hint")
                else -> null
            }
        }.getOrNull() else null
        intent = Intent()
        if (hint != null && PlatformEvents.validHint(hint)) {
            Incoming.post(mapOf("kind" to "notification", "id" to localId()), hint = hint)
            packageManager.getLaunchIntentForPackage(packageName)?.let { launch ->
                startActivity(launch.addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP))
            }
        }
        finish()
    }

    companion object {
        const val OPEN = "dev.omachine.roamie.NOTIFICATION_OPEN"
        private const val PREFIX = "roamie://notification/"
    }
}
