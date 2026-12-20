// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import org.json.JSONObject
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

/** The official connector keeps the subscription's private key on this device. */
class UnifiedService : PushService() {
    private val provider = NotificationTransports.UNIFIED

    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        if (endpoint.temporary) return
        val keys = endpoint.pubKeySet
        if (keys == null) {
            PlatformEvents.report(this, provider, PlatformEvents.FAILED, instance)
            return
        }
        val webPush = JSONObject().put("p256dh", keys.pubKey).put("auth", keys.auth)
        PlatformEvents.address(this, provider, endpoint.url, instance, webPush)
    }

    override fun onMessage(message: PushMessage, instance: String) {
        if (!message.decrypted || message.content.size > 112) return
        PlatformEvents.report(this, provider, PlatformEvents.HINT, instance, message.content.decodeToString())
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        PlatformEvents.report(this, provider, PlatformEvents.FAILED, instance)
    }

    override fun onUnregistered(instance: String) {
        PlatformEvents.report(this, provider, PlatformEvents.UNREGISTERED, instance)
    }
}
