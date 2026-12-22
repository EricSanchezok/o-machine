// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.probe

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build
import java.io.File
import java.util.UUID

// Only present in the separate androidTest APK. The real connector on the
// phone owns the key. This distributor never sees the plaintext hint.
private const val PHONE = "dev.omachine.roamie"
private const val CONNECTOR = "org.unifiedpush.android.connector."
private const val DISTRIBUTOR = "org.unifiedpush.android.distributor."
private fun routes(context: Context) = context.getSharedPreferences("routes", Context.MODE_PRIVATE)

class Distributor : BroadcastReceiver() {
    @Suppress("DEPRECATION")
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == DISTRIBUTOR + "MESSAGE_ACK") return
        val source = if (Build.VERSION.SDK_INT >= 34) sentFromPackage else
            intent.getParcelableExtra<PendingIntent>("pi")?.creatorPackage
        if (source != PHONE) return
        val token = intent.getStringExtra("token")?.takeIf { it.length in 1..300 } ?: return
        val index = routes(context)
        val device = index.getString("device", null) ?: return
        val id = index.getString("token.$token", null)
        if (intent.action == DISTRIBUTOR + "UNREGISTER") {
            if (id != null) index.edit().remove("id.$id").remove("token.$token").apply()
        } else if (intent.action == DISTRIBUTOR + "REGISTER") {
            val route = id ?: UUID.randomUUID().toString()
            index.edit().putString("id.$route", token).putString("token.$token", route).apply()
            context.sendBroadcast(Intent(CONNECTOR + "NEW_ENDPOINT").setPackage(PHONE)
                .putExtra("token", token)
                .putExtra("endpoint", "http://127.0.0.1:49374/push/$device/$route")
                .putExtra("id", UUID.randomUUID().toString()))
        }
    }
}

class Inject : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val index = routes(context)
        val device = intent.getStringExtra("device")
        if (device != null && Regex("emulator-[0-9]{4,5}").matches(device)) {
            index.edit().putString("device", device).apply()
            resultCode = 200
            return
        }
        val file = File(context.filesDir, "wire")
        if (!file.isFile || file.length() !in 37L..8192L) return
        val bytes = file.readBytes()
        if (!file.delete()) return
        val id = bytes.decodeToString(0,36)
        val token = index.getString("id.$id",null) ?: return
        context.sendBroadcast(Intent(CONNECTOR + "MESSAGE").setPackage(PHONE)
            .putExtra("token", token)
            .putExtra("bytesMessage", bytes.copyOfRange(36, bytes.size))
            .putExtra("id", UUID.randomUUID().toString()))
        resultCode = 201
    }
}
