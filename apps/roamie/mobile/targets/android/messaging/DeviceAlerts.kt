// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import androidx.core.app.NotificationCompat
import dev.omachine.roamie.notifications.R

/** Neutral OS presentation only. No decrypted route, source ID or visible message content. */
internal class DeviceAlerts(private val context: Context) {
    private val manager = context.getSystemService(NotificationManager::class.java)
    private val localized get() = context.localized()

    fun ensureChannel() {
        val title = localized.getString(R.string.roamie_activity_channel)
        manager.createNotificationChannel(NotificationChannel(CHANNEL, title, NotificationManager.IMPORTANCE_DEFAULT))
    }

    private val channelBlocked: Boolean
        get() = manager.getNotificationChannel(CHANNEL)?.importance == NotificationManager.IMPORTANCE_NONE

    fun permitted(): Boolean = manager.areNotificationsEnabled() && !channelBlocked

    fun needsRuntimePermission(): Boolean = Build.VERSION.SDK_INT >= 33 &&
        context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED

    fun settingsIntent(): Intent {
        val intent = if (manager.areNotificationsEnabled() && channelBlocked) {
            Intent(Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_CHANNEL_ID, CHANNEL)
        } else {
            Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
        }
        return intent.putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }

    fun post(instance: String, hint: String) {
        if (needsRuntimePermission()) return
        ensureChannel()
        if (!permitted()) return
        val open = Intent(context, RoamieNotificationActivity::class.java)
            .setAction(RoamieNotificationActivity.OPEN).putExtra("roamie_hint", hint)
        val target = PendingIntent.getActivity(context, hint.hashCode(), open,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val verification = hint.startsWith("c1.")
        val body = localized.getString(
            if (verification) R.string.roamie_verification_body else R.string.roamie_activity_body
        )
        val alert = NotificationCompat.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.roamie_notification)
            .setContentTitle("Roamie")
            .setContentText(body)
            .setCategory(NotificationCompat.CATEGORY_STATUS)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setOnlyAlertOnce(true)
            .setAutoCancel(true)
            .setTimeoutAfter(if (verification) 300_000L else 86_400_000L)
            .setContentIntent(target).build()
        manager.notify(tag(instance), hint.hashCode(), alert)
    }

    fun cancel(instance: String) {
        manager.activeNotifications.filter { it.tag == tag(instance) }.forEach {
            manager.cancel(it.tag, it.id)
        }
    }

    private fun tag(instance: String) = "roamie.activity.${instance.hashCode()}"
    companion object { const val CHANNEL = "roamie.activity" }
}
