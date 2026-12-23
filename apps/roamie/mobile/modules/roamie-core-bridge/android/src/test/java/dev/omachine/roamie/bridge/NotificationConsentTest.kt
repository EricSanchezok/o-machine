// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import dev.omachine.roamie.notifications.PlatformEvents
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class NotificationConsentTest {
    @Test fun anAddressRequestKeepsItsDeadlineAcrossRestartsAndClockChanges() {
        val pending = NotificationConsent.Choice(
            "device", "push", "huawei", null, "requesting",
            changedAt = 1_000, previouslyReady = false, requestId = "req-1",
        )
        assertEquals(31_000L, pending.addressDeadline)
        assertFalse(pending.expired(30_999))
        assertEquals("requesting", pending.displayedPhase(30_999))
        assertTrue(pending.expired(31_000))
        assertEquals("failed", pending.displayedPhase(31_000))
        assertTrue(pending.expired(999))
        assertFalse(pending.copy(phase = "ready").expired(45_000))
        assertFalse(pending.shouldRefresh(31_000, false))
    }

    @Test fun coldFailureAndStaleCallbacksNeverLoopOrAbortANewerRetry() {
        val initial = NotificationConsent.Choice(
            "device", "push", "huawei", null, "requesting",
            changedAt = 1_000, previouslyReady = false, requestId = "req-1",
        )
        assertEquals("failed", initial.coldPhaseAfter(PlatformEvents.FAILED))
        assertEquals("refresh", initial.coldPhaseAfter(PlatformEvents.ADDRESS))

        val failedInitial = initial.copy(phase = "failed")
        assertFalse(failedInitial.shouldRefresh(5_000, false))

        val retry = initial.copy(changedAt = 40_000, requestId = "req-2")
        assertFalse(initial.matchesCallback(retry))
        assertTrue(retry.matchesCallback(retry))

        val refreshRequest = initial.copy(previouslyReady = true, simplifiedChinese = true, requestId = "req-3")
        assertEquals("refresh", refreshRequest.coldPhaseAfter(PlatformEvents.FAILED))
        assertEquals("refresh", refreshRequest.displayedPhase(31_000))
        assertFalse(refreshRequest.shouldRefresh(20_000, true))
        assertTrue(refreshRequest.shouldRefresh(31_000, true))
    }
}
