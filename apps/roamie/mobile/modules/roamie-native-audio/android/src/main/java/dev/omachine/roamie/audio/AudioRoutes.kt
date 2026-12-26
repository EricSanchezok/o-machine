// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.audio

import android.content.Context
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import androidx.core.content.ContextCompat
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.withContext

data class AudioRoute(val id: String, val name: String) {
    internal val isAccessory get() = name == "wired" || name == "bluetooth"
}

internal fun supportsLegacyCalls(type: Int): Boolean = when (type) {
    AudioDeviceInfo.TYPE_WIRED_HEADSET, AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
    AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
    AudioDeviceInfo.TYPE_HEARING_AID -> true
    else -> false
}

enum class AudioRouteMode {
    CALL,
    HOLD_CAPTURE,
    MEDIA_PLAYBACK;

    val isCall: Boolean get() = this == CALL
}

/** Own audio focus for the active capture, playback, or hands-free call lifetime.
 * A focus gain never restarts input. */
class AudioRoutes(context: Context, private val onLoss: (Loss) -> Unit) {
    enum class Loss { FOCUS, OUTPUT }

    private val changes = AtomicLong()
    internal val revision: Long get() = changes.get()

    private fun refresh() {
        changes.incrementAndGet()
        updates.trySend(Unit)
    }

    private val mainExecutor = ContextCompat.getMainExecutor(context)
    private val updates = Channel<Unit>(Channel.CONFLATED)
    private val verifyOutput = AtomicBoolean(false)
    private var deviceCallback: AudioDeviceCallback? = null
    private var stopObservingDevice: (() -> Unit)? = null
    private val manager = checkNotNull(context.getSystemService(AudioManager::class.java))
    private val mainHandler = Handler(Looper.getMainLooper())
    @Volatile private var focus: AudioFocusRequest? = null
    @Volatile private var callActive = false
    private var automaticSpeaker = false
    private var recoveryAvailable = false
    private var previousMode = AudioManager.MODE_NORMAL
    private var previousSpeaker = false
    private var callOutput = CallOutput()

    private fun routeName(device: AudioDeviceInfo): String? = when (device.type) {
        AudioDeviceInfo.TYPE_BUILTIN_SPEAKER, AudioDeviceInfo.TYPE_BUILTIN_SPEAKER_SAFE -> "speaker"
        AudioDeviceInfo.TYPE_BUILTIN_EARPIECE -> "earpiece"
        AudioDeviceInfo.TYPE_BLUETOOTH_A2DP, AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_BLE_HEADSET,
        AudioDeviceInfo.TYPE_BLE_SPEAKER, AudioDeviceInfo.TYPE_HEARING_AID -> "bluetooth"
        AudioDeviceInfo.TYPE_WIRED_HEADPHONES, AudioDeviceInfo.TYPE_WIRED_HEADSET,
        AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_USB_DEVICE -> "wired"
        else -> null
    }

    private fun isPrivateOutput(device: AudioDeviceInfo): Boolean =
        device.isSink && routeName(device) in setOf("wired", "bluetooth")

    // A media sink can be paired without supporting voice calls. Since API 31
    // only devices in AudioManager.getAvailableCommunicationDevices are selectable.
    private fun hasCallAccessory(options: List<AudioRoute>): Boolean {
        if (Build.VERSION.SDK_INT >= 31) return options.any { it.isAccessory }
        return manager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).any {
            it.isSink && supportsLegacyCalls(it.type)
        }
    }

    // Clearing the device also reads the current route. Concurrent readers can
    // wait for the platform timeout during a switch. Serialize all route access,
    // keep the system callbacks off that lock, and publish after releasing it.
    // https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/services/core/java/com/android/server/audio/AudioService.java
    suspend fun observe(report: (String, List<AudioRoute>) -> Unit) = withContext(Dispatchers.IO) {
        for (change in updates) {
            val snapshot = try {
                readRoutes()
            } catch (_: RuntimeException) {
                // Losing route metadata must not fail a working audio stream.
                continue
            } ?: continue
            if (focus === snapshot.owner) {
                if (snapshot.lost) onLoss(Loss.OUTPUT)
                else report(snapshot.selectedId, snapshot.options)
            }
        }
    }

    private class RouteSnapshot(
        val owner: AudioFocusRequest,
        val selectedId: String,
        val options: List<AudioRoute>,
        val lost: Boolean = false,
    )

    @Synchronized
    private fun readRoutes(): RouteSnapshot? {
        val owner = focus ?: return null
        if (!callActive) return null
        val options = available()
        val connected = hasCallAccessory(options)
        if (verifyOutput.getAndSet(false) && callOutput.isOutputLost(options, connected)) {
            return RouteSnapshot(owner, "", options, lost = true)
        }
        if (connected) observeAccessory()
        return RouteSnapshot(owner, current(), options)
    }

    private fun observeAccessory() {
        callOutput.observeAccessory()
        if (automaticSpeaker) {
            automaticSpeaker = false
            clearAutomaticSpeaker()
        }
    }

    @Suppress("DEPRECATION")
    private fun available(): List<AudioRoute> {
        if (Build.VERSION.SDK_INT >= 31) {
            return manager.availableCommunicationDevices.mapNotNull { device ->
                routeName(device)?.let { AudioRoute(device.id.toString(), it) }
            }
        }
        return listOf(AudioRoute("auto", "auto"), AudioRoute("speaker", "speaker"))
    }

    @Suppress("DEPRECATION")
    private fun current(): String = if (Build.VERSION.SDK_INT >= 31) {
        manager.communicationDevice?.id?.toString() ?: "auto"
    } else if (manager.isSpeakerphoneOn) "speaker" else "auto"

    @Suppress("DEPRECATION")
    private fun applyCommunicationRoute(id: String) {
        if (Build.VERSION.SDK_INT >= 31) {
            val target = manager.availableCommunicationDevices.firstOrNull { it.id.toString() == id }
                ?: throw CallOutputLost()
            if (!manager.setCommunicationDevice(target)) throw CallOutputLost()
        } else {
            manager.isSpeakerphoneOn = id == "speaker"
        }
    }

    @Suppress("DEPRECATION")
    @Synchronized
    fun select(id: String): List<AudioRoute> {
        val options = available()
        if (options.none { it.id == id }) throw CallOutputLost()
        if (focus != null && callActive) {
            applyCommunicationRoute(id)
        }
        automaticSpeaker = false
        recoveryAvailable = false
        callOutput.select(id, id == "auto" && hasCallAccessory(options))
        refresh()
        return options
    }

    @Suppress("DEPRECATION")
    @Synchronized
    fun acquire(mode: AudioRouteMode) {
        if (focus != null) return
        val forCall = mode.isCall
        lateinit var request: AudioFocusRequest
        request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
            .setAudioAttributes(speechAttributes(forCall))
            .setWillPauseWhenDucked(true)
            .setOnAudioFocusChangeListener({ reason ->
                if (focus === request && reason < 0) onLoss(Loss.FOCUS)
            }, mainHandler).build()
        previousMode = manager.mode
        if (Build.VERSION.SDK_INT < 31) previousSpeaker = manager.isSpeakerphoneOn
        check(manager.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        focus = request
        verifyOutput.set(false)
        try {
            val callback = object : AudioDeviceCallback() {
                override fun onAudioDevicesAdded(added: Array<out AudioDeviceInfo>) {
                    if (focus === request) refresh()
                }

                override fun onAudioDevicesRemoved(removed: Array<out AudioDeviceInfo>) {
                    if (focus !== request) return
                    val privateRemoved = removed.any(::isPrivateOutput)
                    if (!callActive) {
                        if (privateRemoved) onLoss(Loss.OUTPUT)
                        return
                    }
                    if (privateRemoved) verifyOutput.set(true)
                    refresh()
                }
            }
            deviceCallback = callback
            manager.registerAudioDeviceCallback(callback, mainHandler)
            callActive = forCall
            if (forCall) {
                manager.mode = AudioManager.MODE_IN_COMMUNICATION
                if (Build.VERSION.SDK_INT >= 31) {
                    val listener = AudioManager.OnCommunicationDeviceChangedListener {
                        if (focus === request) refresh()
                    }
                    manager.addOnCommunicationDeviceChangedListener(mainExecutor, listener)
                    stopObservingDevice = { manager.removeOnCommunicationDeviceChangedListener(listener) }
                }
                val options = available()
                val connected = hasCallAccessory(options)
                val choice = callOutput.resume(options, connected)
                recoveryAvailable = choice == null
                if (choice != null) applyCommunicationRoute(choice)
                else if (!connected) preferSpeaker()
                refresh()
            }
        } catch (failure: Exception) {
            release()
            throw failure
        }
    }

    @Suppress("DEPRECATION")
    private fun preferSpeaker() {
        if (Build.VERSION.SDK_INT >= 31) {
            val speaker = manager.availableCommunicationDevices.firstOrNull { routeName(it) == "speaker" }
            if (speaker != null) automaticSpeaker = manager.setCommunicationDevice(speaker)
        } else {
            manager.isSpeakerphoneOn = true
            automaticSpeaker = true
        }
    }

    internal data class PlaybackRoute(val name: String, val accepted: Boolean)

    // An AudioManager selection is a request. Only a playing track reports its
    // actual output. Run this check on the writer, never the microphone thread.
    @Synchronized
    internal fun playbackRoute(devices: List<AudioDeviceInfo>, expectedRevision: Long): PlaybackRoute {
        if (revision != expectedRevision) return PlaybackRoute("unknown", false)
        if (!callActive || focus == null) throw CallOutputLost()
        if (devices.isEmpty()) return PlaybackRoute("unknown", false)
        val routes = devices.map { device ->
            val name = routeName(device) ?: "unknown"
            AudioRoute(if (Build.VERSION.SDK_INT >= 31) device.id.toString() else name, name)
        }
        // A track can reroute before the device callback reaches the observer.
        val options = available()
        if (routes.any { it.isAccessory } || hasCallAccessory(options)) observeAccessory()
        val rejected = routes.firstOrNull { !callOutput.accepts(it) }
        if (rejected == null) return PlaybackRoute(routes.first().name, true)

        if (recoveryAvailable && routes.size == 1 &&
            (rejected.name == "earpiece" || rejected.name == "speaker")) {
            val target = callOutput.recoveryTarget(options)
            if (target != null) {
                recoveryAvailable = false
                if (target.name == "speaker") preferSpeaker() else applyCommunicationRoute(target.id)
            }
        }
        return PlaybackRoute(rejected.name, false)
    }

    @Suppress("DEPRECATION")
    private fun clearAutomaticSpeaker() {
        runCatching {
            if (Build.VERSION.SDK_INT >= 31) manager.clearCommunicationDevice()
            else manager.isSpeakerphoneOn = false
        }
    }

    @Suppress("DEPRECATION")
    private fun restoreRoute() {
        runCatching {
            if (Build.VERSION.SDK_INT >= 31) manager.clearCommunicationDevice()
            else manager.isSpeakerphoneOn = previousSpeaker
        }
    }

    @Synchronized
    fun release() {
        val request = focus ?: return
        focus = null
        changes.incrementAndGet()
        verifyOutput.set(false)
        deviceCallback?.let { runCatching { manager.unregisterAudioDeviceCallback(it) } }
        deviceCallback = null
        runCatching { stopObservingDevice?.invoke() }
        stopObservingDevice = null
        if (callActive) {
            callActive = false
            automaticSpeaker = false
            recoveryAvailable = false
            restoreRoute()
            runCatching { manager.mode = previousMode }
        }
        runCatching { manager.abandonAudioFocusRequest(request) }
    }

    @Synchronized
    fun reset() {
        release()
        callOutput = CallOutput()
    }
}
