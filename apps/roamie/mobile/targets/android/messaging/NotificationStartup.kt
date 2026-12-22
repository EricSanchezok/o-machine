// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import android.os.UserManager
import androidx.startup.Initializer
import dev.omachine.roamie.notifications.NotificationTransports

/** Initialize previously selected clients before a cold messaging service starts. */
class NotificationStartup : Initializer<Unit> {
    override fun create(context: Context) {
        if (!context.getSystemService(UserManager::class.java).isUserUnlocked) return
        if (!DeviceAlerts(context).permitted()) return
        val providers = NotificationConsent(context).all().filter { it.phase != "failed" }
            .map { it.provider }.toSet()
        if (providers.isNotEmpty()) NotificationTransports.restore(context, providers)
    }

    override fun dependencies(): List<Class<out Initializer<*>>> = emptyList()
}
