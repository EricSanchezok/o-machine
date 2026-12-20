// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.text.format.DateFormat
import androidx.core.app.NotificationCompat
import dev.omachine.roamie.notifications.R as Alerts
import uniffi.o_machine_roamie_ffi.ProgressCard
import java.util.Date

/** Serialize the worker, launcher and swipe callbacks. No names or routing identities in this cache. */
internal object ProgressSurfaces {
    private const val CHANNEL = "roamie.progress"
    private const val NOTIFICATION = 1
    private const val FRESH_MS = 120_000L
    private fun cache(context: Context) = context.getSharedPreferences(CHANNEL, Context.MODE_PRIVATE)

    @Synchronized
    fun publish(context: Context, card: ProgressCard?) {
        val store = cache(context)
        val edit = store.edit()
        if (card == null) {
            edit.clear()
        } else {
            if (card.reference != store.getString("reference", null) || !card.running) edit.remove("dismissed")
            edit.putString("reference", card.reference).putLong("observed", card.observedAtMs)
                .putLong("expiry", card.expiresAtMs).putBoolean("running", card.running)
        }
        edit.apply()
        refresh(context)
    }

    @Synchronized
    fun dismiss(context: Context, reference: String) {
        val store = cache(context)
        if (reference == store.getString("reference", null) && store.getBoolean("running", false)) {
            store.edit().putBoolean("dismissed", true).apply()
        }
    }

    @Synchronized
    fun refresh(context: Context) {
        val store = cache(context)
        val now = System.currentTimeMillis()
        val observed = store.getLong("observed", 0)
        val expiry = store.getLong("expiry", 0)
        val card = store.getString("reference", null)?.takeIf { now in observed until expiry }
            ?.let { ProgressCard(it, observed, expiry, store.getBoolean("running", false)) }
        if (card == null && store.contains("reference")) store.edit().clear().apply()
        val freshUntil = minOf(expiry, observed + FRESH_MS)
        val working = card?.running == true && now < freshUntil
        val strings = context.localized()
        val title = strings.getString(when {
            card == null -> R.string.roamie_widget_title
            working -> R.string.roamie_progress_running
            else -> R.string.roamie_progress_idle
        })
        val observedTime = card?.let { DateFormat.getTimeFormat(strings).format(Date(it.observedAtMs)) }
        val detail = if (observedTime == null) strings.getString(R.string.roamie_widget_open)
        else strings.getString(R.string.roamie_progress_observed, observedTime)
        // An unavailable launcher or denied alert must not terminate the runtime subscription.
        runCatching {
            RoamieWidget.render(context, card?.reference, title, detail, observedTime, if (working) freshUntil else card?.expiresAtMs)
        }
        runCatching {
            val manager = context.getSystemService(NotificationManager::class.java)
            if (card != null && working && !store.getBoolean("dismissed", false) && notificationsEnabled(context)) {
                val alert = NotificationCompat.Builder(context, CHANNEL)
                    .setSmallIcon(Alerts.drawable.roamie_notification)
                    .setContentTitle(title).setContentText(detail)
                    .setContentIntent(ProgressLinks.open(context, card.reference))
                    .setDeleteIntent(ProgressLinks.dismiss(context, card.reference))
                    .setCategory(NotificationCompat.CATEGORY_STATUS)
                    .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
                    .setOnlyAlertOnce(true).setSilent(true)
                    .setWhen(observed).setShowWhen(false)
                    .setTimeoutAfter(freshUntil - now)
                    .build()
                manager.notify(CHANNEL, NOTIFICATION, alert)
            } else {
                manager.cancel(CHANNEL, NOTIFICATION)
            }
        }
    }

    fun notificationsEnabled(context: Context): Boolean {
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) return false
        val manager = context.getSystemService(NotificationManager::class.java)
        val name = context.localized().getString(R.string.roamie_progress_channel)
        manager.createNotificationChannel(NotificationChannel(CHANNEL, name, NotificationManager.IMPORTANCE_LOW))
        return manager.areNotificationsEnabled() &&
            manager.getNotificationChannel(CHANNEL)?.importance != NotificationManager.IMPORTANCE_NONE
    }
}
