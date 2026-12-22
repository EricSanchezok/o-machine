// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class TransportTest {
    private val channels = listOf("huawei","honor","oppo","vivo","xiaomi","fcm")

    @Test fun preferMatchingVendorAndUseGoogleOnlyWhenPresent() {
        assertEquals(listOf("honor","fcm"), candidateProviders("HUAWEI","Honor",true,channels))
        assertEquals(listOf("xiaomi","fcm"), candidateProviders("Xiaomi","POCO",true,channels))
        assertEquals(listOf("oppo"), candidateProviders("oneplus","Oneplus",false,channels))
        assertEquals(listOf("vivo"), candidateProviders("vivo","iQOO",false,channels))
        assertEquals(listOf("huawei"), candidateProviders("HUAWEI","Huawei",false,channels))
        assertEquals(listOf("fcm"), candidateProviders("Google","Pixel",true,channels))
        assertEquals(emptyList(), candidateProviders("AOSP","generic",false,channels))
        assertEquals(emptyList(), candidateProviders("Xiaomi","Redmi",false,listOf("fcm")))
    }

    @Test fun limitIntentFieldsToOneVersionedHint() {
        val registration = "q".repeat(22)
        val challenge = "c1.$registration.${"a".repeat(43)}"
        val activity = "n1.$registration.${"a".repeat(86)}"
        assertTrue(PlatformEvents.validHint(challenge))
        assertTrue(PlatformEvents.validHint(activity))
        for (value in listOf(null, "", "n1", "$challenge.", "$activity?bot=test",
                activity.dropLast(1), challenge.replaceFirst("c1", "n1"))) {
            assertFalse(PlatformEvents.validHint(value))
        }
    }
}
