// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.Manifest.permission.ACCESS_COARSE_LOCATION
import android.Manifest.permission.ACCESS_FINE_LOCATION
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager.PERMISSION_GRANTED
import android.location.Location
import android.location.LocationManager
import android.os.Build
import android.os.Looper
import android.os.SystemClock
import androidx.core.location.LocationListenerCompat
import androidx.core.location.LocationManagerCompat
import androidx.core.location.LocationRequestCompat
import expo.modules.interfaces.permissions.Permissions
import kotlin.coroutines.resume
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.o_machine_roamie_ffi.LocationFix
import uniffi.o_machine_roamie_ffi.LocationPermission
import uniffi.o_machine_roamie_ffi.LocationPurpose
import uniffi.o_machine_roamie_ffi.LocationReading
import uniffi.o_machine_roamie_ffi.LocationSensor

internal const val COARSE_MAX_AGE_NANOS: Long = 120_000_000_000L
internal const val PRECISE_ACCEPT_ACCURACY_M: Float = 100f
internal const val PRECISE_PRIMARY_BUDGET_MS: Long = 8_000L
internal const val CURRENT_SAMPLE_TIMEOUT_MS: Long = 12_000L
internal const val COARSE_SAMPLE_TIMEOUT_MS: Long = 2_000L

internal fun selectLocationProviders(
    sdkInt: Int,
    precise: Boolean,
    isEnabled: (String) -> Boolean,
): List<String> {
    if (sdkInt >= 31 && isEnabled(LocationManager.FUSED_PROVIDER)) {
        return listOf(LocationManager.FUSED_PROVIDER)
    }
    return buildList {
        if (precise && isEnabled(LocationManager.GPS_PROVIDER)) {
            add(LocationManager.GPS_PROVIDER)
        }
        if (isEnabled(LocationManager.NETWORK_PROVIDER)) {
            add(LocationManager.NETWORK_PROVIDER)
        }
    }
}

internal fun monotonicAgeMs(
    elapsedNanos: Long,
    nowNanos: Long = SystemClock.elapsedRealtimeNanos(),
): ULong? {
    if (elapsedNanos <= 0L) return null
    if (elapsedNanos - nowNanos > 1_000_000_000L) return null
    val ageNanos = (nowNanos - elapsedNanos).coerceAtLeast(0L)
    return (ageNanos / 1_000_000L).toULong()
}

/** No Play Services dependency. No listener survives the single answer, focus loss or timeout. */
internal class PhoneLocation(
    private val context: Context,
    private val window: WindowPresence,
    private val permissions: () -> Permissions?,
) : LocationSensor {
    private val manager = context.getSystemService(LocationManager::class.java)
    private val preferences = context.devicePreferences

    private fun clearDeniedPreference() {
        if (preferences.getBoolean("locationDenied", false)) {
            preferences.edit().remove("locationDenied").apply()
        }
    }

    private fun permission(): LocationPermission = when {
        context.checkSelfPermission(ACCESS_FINE_LOCATION) == PERMISSION_GRANTED -> {
            clearDeniedPreference()
            LocationPermission.PRECISE
        }
        context.checkSelfPermission(ACCESS_COARSE_LOCATION) == PERMISSION_GRANTED -> {
            clearDeniedPreference()
            LocationPermission.APPROXIMATE
        }
        preferences.getBoolean("locationDenied", false) -> LocationPermission.DENIED
        else -> LocationPermission.UNDETERMINED
    }

    private suspend fun requestPermission() {
        var asked = false
        window.guardPermissionRequest {
            val service = permissions() ?: throw HostFailure(HostFailureCode.PERMISSION_REQUIRED)
            asked = true
            suspendCancellableCoroutine { continuation ->
                service.askForPermissions({
                    if (continuation.isActive) continuation.resume(Unit)
                }, ACCESS_COARSE_LOCATION, ACCESS_FINE_LOCATION)
            }
        }
        // Classify the window transition first (guardPermissionRequest throws on Home,
        // Lock, Back, or focus loss). Only persist denial after an uninterrupted return
        // without any grant, preserving the single-prompt policy on deliberate denial.
        if (asked) {
            val granted = context.checkSelfPermission(ACCESS_FINE_LOCATION) == PERMISSION_GRANTED ||
                context.checkSelfPermission(ACCESS_COARSE_LOCATION) == PERMISSION_GRANTED
            if (granted) {
                clearDeniedPreference()
            } else {
                preferences.edit().putBoolean("locationDenied", true).apply()
            }
        }
    }

    override suspend fun waitInteractive(): Boolean = withContext(Dispatchers.Main.immediate) {
        window.awaitInteractive() != null
    }

    override suspend fun observe(purpose: LocationPurpose): LocationReading? = withContext(Dispatchers.Main.immediate) {
        val epoch = window.interactiveEpoch() ?: return@withContext null
        try {
            if (purpose == LocationPurpose.CURRENT && permission() == LocationPermission.UNDETERMINED) {
                requestPermission()
            }
            val access = permission()
            val allowed = access == LocationPermission.PRECISE || access == LocationPermission.APPROXIMATE
            val fix = if (allowed && purpose != LocationPurpose.PERMISSION && window.interactiveEpoch() == epoch) {
                sample(purpose, access)
            } else null
            if (window.interactiveEpoch() != epoch) return@withContext null
            val finalAccess = permission()
            LocationReading(finalAccess, fix?.takeIf { access == finalAccess && it.hasAccuracy() }?.let {
                monotonicAgeMs(it.elapsedRealtimeNanos)?.let { ageMs ->
                    LocationFix(it.latitude, it.longitude, it.accuracy.toDouble(), ageMs)
                }
            })
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: HostFailure) {
            null
        } catch (_: RuntimeException) {
            // Providers and runtime permission can disappear during a read.
            LocationReading(permission(), null)
        }
    }

    @SuppressLint("MissingPermission")
    private suspend fun sample(purpose: LocationPurpose, access: LocationPermission): Location? {
        val service = manager ?: return null
        val current = purpose == LocationPurpose.CURRENT
        val precise = current && access == LocationPermission.PRECISE
        val started = SystemClock.elapsedRealtimeNanos()
        val providers = selectLocationProviders(Build.VERSION.SDK_INT, precise, service::isProviderEnabled)
        if (!current) {
            // Prefer recent cached readings. A cold start can request a low-power fix.
            (providers + LocationManager.PASSIVE_PROVIDER)
                .mapNotNull { service.getLastKnownLocation(it) }
                .filter { it.hasAccuracy() && started - it.elapsedRealtimeNanos in 0..COARSE_MAX_AGE_NANOS }
                .maxByOrNull { it.elapsedRealtimeNanos }?.let { return it }
        }
        if (providers.isEmpty()) return null
        val request = LocationRequestCompat.Builder(1_000L)
            .setQuality(if (precise) LocationRequestCompat.QUALITY_HIGH_ACCURACY else LocationRequestCompat.QUALITY_LOW_POWER)
            .build()
        val minElapsedNanos = if (current) started else (started - COARSE_MAX_AGE_NANOS).coerceAtLeast(1L)
        val listener = FreshLocationListener(
            minElapsedNanos = minElapsedNanos,
            preferHighAccuracy = precise,
        )
        return withTimeoutOrNull(if (current) CURRENT_SAMPLE_TIMEOUT_MS else COARSE_SAMPLE_TIMEOUT_MS) {
            val interruption = launch {
                window.awaitInterruption()
                listener.interrupt()
            }
            val convergence = if (precise) {
                launch {
                    delay(PRECISE_PRIMARY_BUDGET_MS)
                    listener.allowFallback()
                }
            } else null
            try {
                for (provider in providers) {
                    LocationManagerCompat.requestLocationUpdates(service, provider, request, listener, Looper.getMainLooper())
                }
                listener.result.await()
            } finally {
                convergence?.cancel()
                interruption.cancel()
                LocationManagerCompat.removeUpdates(service, listener)
            }
        } ?: listener.fallbackIfUninterrupted()
    }
}

// Evaluate freshness strictly on the monotonic elapsedRealtimeNanos clock so whole-second
// UTC GPS rounding or device wall-clock skew never rejects a valid fix, and hold coarse
// early fixes until high-accuracy converges or the primary budget elapses.
internal class FreshLocationListener(
    private val minElapsedNanos: Long,
    private val preferHighAccuracy: Boolean = false,
    private val acceptAccuracyM: Float = PRECISE_ACCEPT_ACCURACY_M,
    private val nowNanos: () -> Long = { SystemClock.elapsedRealtimeNanos() },
) : LocationListenerCompat {
    val result = CompletableDeferred<Location?>()
    private var bestFallback: Location? = null
    private var fallbackAllowed = !preferHighAccuracy
    private var interrupted = false

    override fun onLocationChanged(location: Location) {
        if (interrupted || !location.hasAccuracy()) return
        val elapsed = location.elapsedRealtimeNanos
        if (elapsed <= 0L || elapsed < minElapsedNanos) return
        if (elapsed - nowNanos() > 1_000_000_000L) return
        if (fallbackAllowed || location.accuracy <= acceptAccuracyM) {
            result.complete(location)
            return
        }
        val current = bestFallback
        if (current == null || location.accuracy < current.accuracy) {
            bestFallback = location
        }
    }

    fun allowFallback() {
        if (interrupted) return
        fallbackAllowed = true
        bestFallback?.let { result.complete(it) }
    }

    fun interrupt() {
        interrupted = true
        bestFallback = null
        result.complete(null)
    }

    fun fallbackIfUninterrupted(): Location? = if (interrupted) null else bestFallback
}
