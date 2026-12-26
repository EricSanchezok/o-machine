// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.pm.PackageManager.PERMISSION_GRANTED
import android.location.Location
import android.location.LocationManager
import androidx.test.platform.app.InstrumentationRegistry
import uniffi.o_machine_roamie_ffi.LocationPermission
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class PhoneLocationTest {
    @Test fun inspectingPermissionNeverOpensThePermissionSheet() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val phone = PhoneLocation(context, WindowPresence {}) { error("unexpected permission request") }
        val fine = context.checkSelfPermission(android.Manifest.permission.ACCESS_FINE_LOCATION) == PERMISSION_GRANTED
        val coarse = context.checkSelfPermission(android.Manifest.permission.ACCESS_COARSE_LOCATION) == PERMISSION_GRANTED
        val permission = phone.permission()
        when {
            fine -> assertEquals(LocationPermission.PRECISE, permission)
            coarse -> assertEquals(LocationPermission.APPROXIMATE, permission)
            else -> assertTrue(permission == LocationPermission.UNDETERMINED || permission == LocationPermission.DENIED)
        }
    }

    @Test fun acceptsMonotonicGpsFixEvenWhenUtcTimeRoundsDown() = runBlocking {
        fun fix(provider: String, utcMs: Long, elapsedNanos: Long, accuracyM: Float) = Location(provider).apply {
            time = utcMs
            elapsedRealtimeNanos = elapsedNanos
            accuracy = accuracyM
        }

        val listener = FreshLocationListener(
            minElapsedNanos = 1_000_000,
            preferHighAccuracy = true,
            nowNanos = { 3_000_000 },
        )
        // Stale monotonic reading is ignored.
        listener.onLocationChanged(fix("gps", 11_000, 900_000, 15f))
        assertFalse(listener.result.isCompleted)
        // Early coarse network fix does not preempt GPS while high-accuracy is preferred.
        val coarseNetwork = fix("network", 11_000, 1_500_000, 1200f)
        listener.onLocationChanged(coarseNetwork)
        assertFalse(listener.result.isCompleted)
        // Fresh GPS fix with whole-second rounded UTC time completes immediately.
        val freshGps = fix("gps", 10_000, 2_000_000, 20f)
        listener.onLocationChanged(freshGps)
        assertTrue(listener.result.isCompleted)
        assertSame(freshGps, listener.result.await())
    }

    @Test fun fallsBackToBestNetworkFixAfterPrimaryBudgetAndHonorsCoarseWindow() = runBlocking {
        fun fix(provider: String, elapsedNanos: Long, accuracyM: Float) = Location(provider).apply {
            elapsedRealtimeNanos = elapsedNanos
            accuracy = accuracyM
        }

        val preciseListener = FreshLocationListener(
            minElapsedNanos = 10_000_000,
            preferHighAccuracy = true,
            nowNanos = { 20_000_000 },
        )
        val rough = fix("network", 12_000_000, 1500f)
        val better = fix("network", 13_000_000, 350f)
        preciseListener.onLocationChanged(rough)
        preciseListener.onLocationChanged(better)
        assertFalse(preciseListener.result.isCompleted)
        preciseListener.allowFallback()
        assertTrue(preciseListener.result.isCompleted)
        assertSame(better, preciseListener.result.await())

        // Coarse listener accepts cached network updates within the 120s window.
        val started = 200_000_000_000L
        val coarseListener = FreshLocationListener(
            minElapsedNanos = started - COARSE_MAX_AGE_NANOS,
            preferHighAccuracy = false,
            nowNanos = { started },
        )
        val recentCached = fix("network", started - 30_000_000_000L, 600f)
        coarseListener.onLocationChanged(recentCached)
        assertTrue(coarseListener.result.isCompleted)
        assertSame(recentCached, coarseListener.result.await())
    }

    @Test fun selectsFusedAloneOnApi31AndPrioritizesGpsOnOlderApis() {
        val allEnabled: (String) -> Boolean = { true }
        assertEquals(
            listOf(LocationManager.FUSED_PROVIDER),
            selectLocationProviders(sdkInt = 31, precise = true, isEnabled = allEnabled),
        )
        assertEquals(
            listOf(LocationManager.GPS_PROVIDER, LocationManager.NETWORK_PROVIDER),
            selectLocationProviders(sdkInt = 30, precise = true, isEnabled = allEnabled),
        )
        assertEquals(
            listOf(LocationManager.NETWORK_PROVIDER),
            selectLocationProviders(sdkInt = 30, precise = false, isEnabled = allEnabled),
        )
        assertEquals(500UL, monotonicAgeMs(elapsedNanos = 1_500_000_000L, nowNanos = 2_000_000_000L))
        assertNull(monotonicAgeMs(elapsedNanos = 0L, nowNanos = 2_000_000_000L))
        assertNull(monotonicAgeMs(elapsedNanos = 5_000_000_000L, nowNanos = 2_000_000_000L))
    }
}
