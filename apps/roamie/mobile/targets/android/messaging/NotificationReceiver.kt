// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.UserManager
import dev.omachine.roamie.notifications.NotificationTransports
import dev.omachine.roamie.notifications.PlatformEvents
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import uniffi.o_machine_roamie_ffi.NativeSecretVault
import uniffi.o_machine_roamie_ffi.recognizesNotification

/** Non-exported ingress for SDK callbacks, including a cold process with no React runtime. */
class NotificationReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != PlatformEvents.ACTION) return
        val provider = intent.getStringExtra("provider") ?: return
        val kind = intent.getStringExtra("kind") ?: return
        val instance = intent.getStringExtra("instance")
        val value = intent.getStringExtra("value")
        val pending = goAsync()
        scope.launch {
            try {
                val app = context.applicationContext
                if (!app.getSystemService(UserManager::class.java).isUserUnlocked) return@launch
                val consent = NotificationConsent(app)
                val recipients = consent.all().filter {
                    it.provider == provider && (instance == null || it.instance == instance)
                }
                if (recipients.isEmpty()) return@launch
                when (kind) {
                    PlatformEvents.HINT, PlatformEvents.OPEN -> {
                        if (value == null || !PlatformEvents.validHint(value)) return@launch
                        deliver(app, recipients, value, kind == PlatformEvents.OPEN)
                    }
                    PlatformEvents.ADDRESS, PlatformEvents.UNREGISTERED, PlatformEvents.FAILED ->
                        recipients.forEach { recipient ->
                            val owner = coordinator
                            if (owner != null) owner.platformResult(recipient, kind, value)
                            else consent.save(recipient.copy(phase = "refresh"))
                        }
                }
            } catch (_: Exception) {
                // Never include external data or vault failures in system logs.
            } finally {
                pending.finish()
            }
        }
    }

    private fun deliver(context: Context, recipients: List<NotificationConsent.Choice>, hint: String, tapped: Boolean) {
        RoamieAndroid.initialize(context)
        val instance = NativeSecretVault(AndroidSecretVault(context)).use { vault ->
            recipients.firstOrNull { choice ->
                recognizesNotification(vault, choice.instance, hint, NotificationTransports.trustedOrigins)
            }?.instance
        } ?: return
        if (tapped) {
            Incoming.post(mapOf("kind" to "notification", "id" to localId()), hint = hint)
            return
        }
        if (hint.startsWith("c1.") && coordinator?.confirmIfVisible(instance, hint) == true) return
        DeviceAlerts(context).post(instance, hint)
    }

    internal companion object {
        private val scope = CoroutineScope(Dispatchers.IO)
        @Volatile var coordinator: NotificationCoordinator? = null
    }
}
