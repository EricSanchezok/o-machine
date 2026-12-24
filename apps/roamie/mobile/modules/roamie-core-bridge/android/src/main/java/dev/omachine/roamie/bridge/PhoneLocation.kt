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
import expo.modules.interfaces.permissions.PermissionsStatus
import kotlin.coroutines.resume
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.o_machine_roamie_ffi.LocationFix
import uniffi.o_machine_roamie_ffi.LocationPermission
import uniffi.o_machine_roamie_ffi.LocationPurpose
import uniffi.o_machine_roamie_ffi.LocationReading
import uniffi.o_machine_roamie_ffi.LocationSensor

/** No Play Services dependency. No listener survives the single answer, focus loss or timeout. */
internal class PhoneLocation(
    private val context: Context,
    private val window: WindowPresence,
    private val permissions: () -> Permissions?,
) : LocationSensor {
    private val manager = context.getSystemService(LocationManager::class.java)
    private val preferences = context.devicePreferences

    private fun permission(): LocationPermission = when {
        context.checkSelfPermission(ACCESS_FINE_LOCATION) == PERMISSION_GRANTED -> LocationPermission.PRECISE
        context.checkSelfPermission(ACCESS_COARSE_LOCATION) == PERMISSION_GRANTED -> LocationPermission.APPROXIMATE
        preferences.getBoolean("locationDenied", false) -> LocationPermission.DENIED
        else -> LocationPermission.UNDETERMINED
    }

    private suspend fun requestPermission() = window.guardPermissionRequest {
        val service = permissions() ?: throw HostFailure("permission_required")
        suspendCancellableCoroutine { continuation ->
            service.askForPermissions({ result ->
                // The system sheet can outlive the tool call. Keep an explicit denial,
                // but let the system prompt again after a temporary grant expires.
                result[ACCESS_COARSE_LOCATION]?.let {
                    preferences.edit().putBoolean("locationDenied", it.status == PermissionsStatus.DENIED).apply()
                }
                if (continuation.isActive) continuation.resume(Unit)
            }, ACCESS_COARSE_LOCATION, ACCESS_FINE_LOCATION)
        }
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
                LocationFix(it.latitude, it.longitude, it.accuracy.toDouble(), it.time)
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
        val started = SystemClock.elapsedRealtimeNanos()
        val providers = buildList {
            if (Build.VERSION.SDK_INT >= 31) add(LocationManager.FUSED_PROVIDER)
            add(LocationManager.NETWORK_PROVIDER)
            if (current && access == LocationPermission.PRECISE) add(LocationManager.GPS_PROVIDER)
        }.filter { service.isProviderEnabled(it) }
        if (!current) {
            // Prefer recent readings. A cold start can request a low-power fix.
            (providers + LocationManager.PASSIVE_PROVIDER)
                .mapNotNull { service.getLastKnownLocation(it) }
                .filter { it.hasAccuracy() && started - it.elapsedRealtimeNanos in 0..120_000_000_000L }
                .maxByOrNull { it.elapsedRealtimeNanos }?.let { return it }
        }
        if (providers.isEmpty()) return null
        val precise = current && access == LocationPermission.PRECISE
        val request = LocationRequestCompat.Builder(1_000L)
            .setQuality(if (precise) LocationRequestCompat.QUALITY_HIGH_ACCURACY else LocationRequestCompat.QUALITY_LOW_POWER)
            .build()
        return withTimeoutOrNull(if (current) 12_000L else 2_000L) {
            val listener = FreshLocationListener(started)
            val interruption = launch {
                window.awaitInterruption()
                listener.result.complete(null)
            }
            try {
                for (provider in providers) {
                    LocationManagerCompat.requestLocationUpdates(service, provider, request, listener, Looper.getMainLooper())
                }
                listener.result.await()
            } finally {
                interruption.cancel()
                LocationManagerCompat.removeUpdates(service, listener)
            }
        }
    }
}

// Some GPS providers round UTC to whole seconds. A new callback can carry a
// timestamp older than the request. Keep listening for a usable observation.
internal class FreshLocationListener(
    private val startedNanos: Long,
    private val startedAtMs: Long = System.currentTimeMillis(),
) : LocationListenerCompat {
    val result = CompletableDeferred<Location?>()

    override fun onLocationChanged(location: Location) {
        if (location.hasAccuracy() && location.elapsedRealtimeNanos >= startedNanos && location.time >= startedAtMs) {
            result.complete(location)
        }
    }
}
