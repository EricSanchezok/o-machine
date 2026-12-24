// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.location.Location
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class PhoneLocationTest {
    @Test fun waitsForBothSensorAndUtcTimeBeforeTakingOneFix() = runBlocking {
        fun fix(utcMs: Long, elapsedNanos: Long) = Location("gps").apply {
            time = utcMs
            elapsedRealtimeNanos = elapsedNanos
            accuracy = 20f
        }

        val listener = FreshLocationListener(startedNanos = 1_000_000, startedAtMs = 10_065)
        listener.onLocationChanged(fix(10_000, 1_500_000))
        listener.onLocationChanged(fix(11_000, 900_000))
        assertFalse(listener.result.isCompleted)
        val fresh = fix(11_000, 2_000_000)
        listener.onLocationChanged(fresh)
        listener.onLocationChanged(fix(12_000, 3_000_000))
        assertTrue(listener.result.isCompleted)
        assertSame(fresh, listener.result.await())
    }
}
