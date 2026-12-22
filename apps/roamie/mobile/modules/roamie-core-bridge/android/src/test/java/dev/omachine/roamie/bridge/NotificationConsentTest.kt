// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class NotificationConsentTest {
    @Test fun anAddressRequestKeepsItsDeadlineAcrossRestartsAndClockChanges() {
        val pending = NotificationConsent.Choice("device", "push", "huawei", null, "requesting", changedAt = 1_000)
        assertEquals(31_000L, pending.addressDeadline)
        assertFalse(pending.expired(30_999))
        assertTrue(pending.expired(31_000))
        assertTrue(pending.expired(999))
        assertFalse(pending.copy(phase = "ready").expired(45_000))
    }
}
