// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import android.content.Intent
import com.huawei.hms.push.RemoteMessage
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Exercise SDK data decoding and Android's intent parser without contacting HMS. */
class HuaweiDeliveryTest {
    private val registration = "a".repeat(22)
    private val hints = listOf("c1.$registration.${"b".repeat(43)}", "n1.$registration.${"c".repeat(86)}")

    @Test fun foregroundDataPreservesTheOpaqueHint() {
        for (hint in hints) {
            val message = RemoteMessage.Builder("test").setMessageId("1")
                .addData("roamie_hint", hint).build()
            assertEquals(hint, JSONObject(message.data).getString("roamie_hint"))
            val received = message.dataOfMap["roamie_hint"]
            assertEquals(hint, received)
            assertTrue(PlatformEvents.validHint(received))
        }
    }

    @Test fun tapResolvesOnlyToTheAppNotificationEntry() {
        for (hint in hints) {
            val intent = Intent.parseUri(
                "intent://notification/$hint#Intent;scheme=roamie;package=dev.omachine.roamie;" +
                    "action=android.intent.action.VIEW;end",
                Intent.URI_INTENT_SCHEME,
            )
            assertEquals(Intent.ACTION_VIEW, intent.action)
            assertEquals("dev.omachine.roamie", intent.`package`)
            assertEquals("roamie://notification/$hint", intent.dataString)
            assertTrue(PlatformEvents.validHint(intent.data?.lastPathSegment))
        }
    }
}
