// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import android.content.Context
import com.google.firebase.FirebaseApp
import com.google.firebase.FirebaseOptions
import com.google.firebase.messaging.FirebaseMessaging
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

internal class FcmTransport(
    private val appId: String,
    private val projectId: String,
    private val senderId: String,
    private val apiKey: String,
) : PlatformTransport {
    override val id = "fcm"

    @Synchronized
    override fun restore(context: Context) {
        val current = FirebaseApp.getApps(context).firstOrNull { it.name == FirebaseApp.DEFAULT_APP_NAME }
        if (current != null) {
            check(current.options.applicationId == appId && current.options.projectId == projectId)
            return
        }
        val options = FirebaseOptions.Builder().setApplicationId(appId)
            .setProjectId(projectId).setGcmSenderId(senderId).setApiKey(apiKey).build()
        FirebaseApp.initializeApp(context, options)
    }

    override fun register(context: Context): Boolean {
        restore(context)
        val client = FirebaseMessaging.getInstance()
        client.isAutoInitEnabled = true
        client.register().addOnFailureListener {
            PlatformEvents.report(context, id, PlatformEvents.FAILED)
        }
        return true
    }

    override fun unregister(context: Context) {
        restore(context)
        val client = FirebaseMessaging.getInstance()
        client.isAutoInitEnabled = false
        client.unregister()
    }
}

class FcmService : FirebaseMessagingService() {
    override fun onRegistered(installationId: String) {
        PlatformEvents.address(this, "fcm", installationId)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        PlatformEvents.report(this, "fcm", PlatformEvents.HINT, value = message.data["roamie_hint"])
    }
}
