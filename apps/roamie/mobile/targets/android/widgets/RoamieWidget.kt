// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.AlarmManager
import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.widget.RemoteViews
import uniffi.o_machine_roamie_ffi.ProgressCard

/** A launcher update reads a display projection. It never opens a session or database. */
class RoamieWidget : AppWidgetProvider() {
    override fun onUpdate(context: Context, manager: AppWidgetManager, ids: IntArray) {
        ProgressSurfaces.refresh(context)
    }

    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == REFRESH) {
            ProgressSurfaces.refresh(context)
        } else if (intent.action == DISMISS) {
            ProgressLinks.parse(intent.dataString)?.let { ProgressSurfaces.dismiss(context, it) }
        } else {
            super.onReceive(context, intent)
        }
    }

    override fun onDisabled(context: Context) { schedule(context, null) }

    companion object {
        private const val REFRESH = "dev.omachine.roamie.REFRESH_PROGRESS"
        internal const val DISMISS = "dev.omachine.roamie.DISMISS_PROGRESS"

        // One inexact, non-waking refresh at a state boundary. No periodic polling
        // when no widget needs a change. Rust independently rejects expired clicks.
        private fun schedule(context: Context, deadline: Long?) {
            val intent = Intent(context, RoamieWidget::class.java).setAction(REFRESH)
            val refresh = PendingIntent.getBroadcast(context, 0, intent, PendingIntent.FLAG_IMMUTABLE)
            val alarms = context.getSystemService(AlarmManager::class.java)
            if (deadline == null) alarms.cancel(refresh)
            else alarms.set(AlarmManager.RTC, deadline, refresh)
        }

        internal fun render(context: Context, card: ProgressCard?, title: String, detail: String, deadline: Long?) {
            val manager = AppWidgetManager.getInstance(context)
            val ids = manager.getAppWidgetIds(ComponentName(context, RoamieWidget::class.java))
            if (ids.isEmpty()) return
            val dark = context.darkAppearance()
            val views = RemoteViews(context.packageName, R.layout.roamie_progress)
            views.setInt(R.id.progress_root, "setBackgroundResource",
                if (dark) R.drawable.roamie_widget_dark else R.drawable.roamie_widget_light)
            views.setTextColor(R.id.progress_title, context.getColor(
                if (dark) R.color.roamie_ink_dark else R.color.roamie_ink_light))
            views.setTextColor(R.id.progress_detail, context.getColor(
                if (dark) R.color.roamie_secondary_dark else R.color.roamie_secondary_light))
            views.setTextViewText(R.id.progress_title, title)
            views.setTextViewText(R.id.progress_detail, detail)
            views.setOnClickPendingIntent(R.id.progress_root, ProgressLinks.open(context, card?.reference))
            manager.updateAppWidget(ids, views)
            schedule(context, deadline)
        }
    }
}
