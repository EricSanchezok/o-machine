// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import dev.omachine.roamie.notifications.NotificationTransports
import org.json.JSONObject
import java.util.Locale

/** Private index for headless delivery. Never stores a token, grant, hint or endpoint. */
internal class NotificationConsent(context: Context) {
    private val index = context.getSharedPreferences("roamie.notifications", Context.MODE_PRIVATE)
    private val preferences = context.getSharedPreferences("roamie.preferences", Context.MODE_PRIVATE)

    data class Choice(
        val instance: String,
        val namespace: String,
        val provider: String,
        val distributor: String?,
        val phase: String,
        val changedAt: Long = System.currentTimeMillis(),
    ) {
        fun expired() = phase == "requesting" && System.currentTimeMillis() - changedAt !in 0..30_000
    }

    fun chinese() = when (preferences.getString("language", "system")) {
        "zh-Hans" -> true
        "en" -> false
        else -> Locale.getDefault().language == "zh" && Locale.getDefault().script != "Hant"
    }

    fun get(instance: String): Choice? {
        val text = index.getString(instance, null) ?: return null
        return runCatching {
            val item = JSONObject(text)
            Choice(instance, item.getString("namespace"), item.getString("provider"),
                item.optString("distributor").ifEmpty { null }, item.getString("phase"), item.getLong("time"))
        }.getOrNull()
    }

    fun all() = index.all.keys.mapNotNull(::get)

    fun save(choice: Choice) {
        val entry = JSONObject().put("namespace", choice.namespace).put("provider", choice.provider)
            .put("distributor", choice.distributor).put("phase", choice.phase).put("time", choice.changedAt)
        if (!index.edit().putString(choice.instance, entry.toString()).commit()) throw HostFailure("storage")
    }

    fun forget(context: Context, instance: String) {
        val previous = get(instance)
        if (!index.edit().remove(instance).commit()) throw HostFailure("storage")
        DeviceAlerts(context).cancel(instance)
        if (previous != null && (previous.provider == NotificationTransports.UNIFIED ||
            all().none { it.provider == previous.provider })) {
            runCatching { NotificationTransports.unregister(context, previous.provider, instance) }
        }
    }
}
