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
import android.graphics.Paint
import android.graphics.Typeface
import android.graphics.drawable.Icon
import android.os.Bundle
import android.view.View
import android.widget.RemoteViews

/** A launcher update reads a display projection. It never opens a session or database. */
class RoamieWidget : AppWidgetProvider() {
    override fun onUpdate(context: Context, manager: AppWidgetManager, ids: IntArray) {
        ProgressSurfaces.refresh(context)
    }

    override fun onAppWidgetOptionsChanged(
        context: Context, manager: AppWidgetManager, id: Int, options: Bundle,
    ) {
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

        internal fun render(
            context: Context, reference: String?, title: String, detail: String,
            observedTime: String?, deadline: Long?,
        ) {
            val manager = AppWidgetManager.getInstance(context)
            val ids = manager.getAppWidgetIds(ComponentName(context, RoamieWidget::class.java))
            if (ids.isEmpty()) return

            val dark = context.darkAppearance()
            val background = if (dark) R.drawable.roamie_widget_dark else R.drawable.roamie_widget_light
            val ink = context.getColor(if (dark) R.color.roamie_ink_dark else R.color.roamie_ink_light)
            val secondary = context.getColor(
                if (dark) R.color.roamie_secondary_dark else R.color.roamie_secondary_light)
            val face = Icon.createWithResource(context, R.drawable.roamie_widget_face).setTint(ink)
            val open = ProgressLinks.open(context, reference)
            val resources = context.resources
            val padding = 2 * resources.getDimension(R.dimen.roamie_widget_padding)
            val faceWidth = resources.getDimension(R.dimen.roamie_widget_face) +
                resources.getDimension(R.dimen.roamie_widget_gap)
            val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
                textSize = resources.getDimension(R.dimen.roamie_widget_detail)
            }
            val detailWidth = paint.measureText(detail)
            val timeWidth = observedTime?.let { paint.measureText(it) } ?: detailWidth
            paint.textSize = resources.getDimension(R.dimen.roamie_widget_title)
            paint.typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            val minimumTextWidth = maxOf(paint.measureText(title), timeWidth)

            // Launcher instances can have different widths. Preserve the action
            // and time at large font scales before reserving space for the face.
            for (id in ids) {
                val widthDp = manager.getAppWidgetOptions(id).getInt(AppWidgetManager.OPTION_APPWIDGET_MIN_WIDTH)
                val width = widthDp * resources.displayMetrics.density - padding
                val showFace = width - faceWidth >= minimumTextWidth
                val textWidth = if (showFace) width - faceWidth else width
                val caption = if (observedTime != null && textWidth < detailWidth) observedTime else detail
                val views = RemoteViews(context.packageName, R.layout.roamie_progress)
                views.setInt(R.id.progress_root, "setBackgroundResource", background)
                views.setImageViewIcon(R.id.progress_face, face)
                views.setViewVisibility(R.id.progress_face, if (showFace) View.VISIBLE else View.GONE)
                views.setTextColor(R.id.progress_title, ink)
                views.setTextColor(R.id.progress_detail, secondary)
                views.setTextViewText(R.id.progress_title, title)
                views.setTextViewText(R.id.progress_detail, caption)
                views.setContentDescription(R.id.progress_detail, detail)
                views.setOnClickPendingIntent(R.id.progress_root, open)
                manager.updateAppWidget(id, views)
            }
            schedule(context, deadline)
        }
    }
}
