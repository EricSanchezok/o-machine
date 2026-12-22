// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Activity
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle

/** Intent identity includes the full reference. Replacing a pin cannot retarget an old click. */
internal object ProgressLinks {
    private const val PREFIX = "roamie://progress/"
    private val link = Regex("${PREFIX}([0-9a-f]{32})")

    fun parse(value: String?): String? = value?.let { link.matchEntire(it)?.groupValues?.get(1) }

    fun open(context: Context, reference: String?): PendingIntent? {
        val intent = if (reference == null) {
            context.packageManager.getLaunchIntentForPackage(context.packageName) ?: return null
        } else {
            Intent(context, ProgressEntryActivity::class.java).setData(Uri.parse(PREFIX + reference))
        }
        return PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE)
    }

    fun dismiss(context: Context, reference: String): PendingIntent {
        val intent = Intent(context, RoamieWidget::class.java).setAction(RoamieWidget.DISMISS)
            .setData(Uri.parse(PREFIX + reference))
        return PendingIntent.getBroadcast(context, 0, intent, PendingIntent.FLAG_IMMUTABLE)
    }
}

class ProgressEntryActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val reference = ProgressLinks.parse(intent.dataString)
        intent = Intent()
        if (savedInstanceState == null && reference != null) {
            Incoming.post(ConversationEntry.Progress(reference))
            packageManager.getLaunchIntentForPackage(packageName)?.let { launch ->
                startActivity(launch.addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP))
            }
        }
        finish()
    }
}
