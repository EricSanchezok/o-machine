// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import dev.omachine.roamie.notifications.NotificationTransports
import org.json.JSONObject

/** Private index for headless delivery. Never stores a token, grant, hint or endpoint. */
internal class NotificationConsent(context: Context) {
    private val preferences = context.devicePreferences
    private val index = context.getSharedPreferences("roamie.notifications", Context.MODE_PRIVATE)

    // The OS grant belongs to this onboarding flow. A later pairing needs its own choice.
    private var grantedAt: Long? = null
    private var firstPairing: String? = null

    val requestedPermission get() = preferences.contains("notifications.requested")

    @Synchronized
    fun recordSystemGrant(granted: Boolean) {
        preferences.edit().putLong("notifications.requested", System.currentTimeMillis()).apply()
        grantedAt = if (granted) android.os.SystemClock.elapsedRealtime() else null
        firstPairing = null
    }

    @Synchronized
    fun hasInitialGrant(instance: String): Boolean {
        val start = grantedAt ?: return false
        if (android.os.SystemClock.elapsedRealtime() - start !in 0..ONBOARDING_INTERVAL) return false
        if (firstPairing == null) firstPairing = instance
        return firstPairing == instance
    }

    fun reminderAt(instance: String, permitted: Boolean): Long {
        val reminder = preferences.getLong("notifications.$instance", 0)
        if (reminder != 0L || permitted) return reminder
        val requested = preferences.getLong("notifications.requested", 0)
        return if (requested > 0) requested + REMINDER_INTERVAL else 0
    }

    @Synchronized
    fun recordReminder(instance: String, dismissed: Boolean) {
        grantedAt = null
        val next = if (dismissed) System.currentTimeMillis() + REMINDER_INTERVAL else 0
        preferences.edit().putLong("notifications.$instance", next).apply()
    }

    @Synchronized
    fun disableReminder(instance: String) {
        grantedAt = null
        preferences.edit().putLong("notifications.$instance", -1).apply()
    }

    companion object {
        const val ADDRESS_TIMEOUT_MS = 30_000L
        private const val ONBOARDING_INTERVAL = 30 * 60 * 1000L
        private const val REMINDER_INTERVAL = 3 * 24 * 60 * 60 * 1000L
    }

    data class Choice(
        val instance: String,
        val namespace: String,
        val provider: String,
        val distributor: String?,
        val phase: String,
        val changedAt: Long = System.currentTimeMillis(),
        val simplifiedChinese: Boolean? = null,
    ) {
        val addressDeadline get() = changedAt + ADDRESS_TIMEOUT_MS
        fun expired(now: Long = System.currentTimeMillis()) =
            phase == "requesting" && now !in changedAt until addressDeadline
    }

    fun get(instance: String): Choice? {
        val text = index.getString(instance, null) ?: return null
        return runCatching {
            val item = JSONObject(text)
            Choice(instance, item.getString("namespace"), item.getString("provider"),
                item.optString("distributor").ifEmpty { null }, item.getString("phase"), item.getLong("time"),
                item.opt("simplifiedChinese") as? Boolean)
        }.getOrNull()
    }

    fun all() = index.all.keys.mapNotNull(::get)

    fun save(choice: Choice) {
        val entry = JSONObject().put("namespace", choice.namespace).put("provider", choice.provider)
            .put("distributor", choice.distributor).put("phase", choice.phase).put("time", choice.changedAt)
            .put("simplifiedChinese", choice.simplifiedChinese)
        if (!index.edit().putString(choice.instance, entry.toString()).commit()) throw HostFailure("storage")
    }

    fun forget(context: Context, instance: String) {
        val previous = get(instance)
        preferences.edit().remove("notifications.$instance").apply()
        if (!index.edit().remove(instance).commit()) throw HostFailure("storage")
        DeviceAlerts(context).cancel(instance)
        if (previous != null && (previous.provider == NotificationTransports.UNIFIED ||
            all().none { it.provider == previous.provider })) {
            runCatching { NotificationTransports.unregister(context, previous.provider, instance) }
        }
    }
}
