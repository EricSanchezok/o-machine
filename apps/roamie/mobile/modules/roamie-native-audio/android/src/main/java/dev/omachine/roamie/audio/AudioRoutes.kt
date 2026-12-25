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
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.withContext

data class AudioRoute(val id: String, val name: String)

enum class AudioRouteMode {
    CALL,
    HOLD_CAPTURE,
    MEDIA_PLAYBACK;

    val isCall: Boolean get() = this == CALL
}

/** Own audio focus for the active capture, playback, or hands-free call lifetime.
 * A focus gain never restarts input. */
class AudioRoutes(context: Context, private val onLoss: () -> Unit) {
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
    private var previousMode = AudioManager.MODE_NORMAL
    private var previousSpeaker = false
    private var output = CallOutput()

    private fun routeName(device: AudioDeviceInfo): String? = when (device.type) {
        AudioDeviceInfo.TYPE_BUILTIN_SPEAKER -> "speaker"
        AudioDeviceInfo.TYPE_BUILTIN_EARPIECE -> "earpiece"
        AudioDeviceInfo.TYPE_BLUETOOTH_A2DP, AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_BLE_HEADSET,
        AudioDeviceInfo.TYPE_BLE_SPEAKER, AudioDeviceInfo.TYPE_HEARING_AID -> "bluetooth"
        AudioDeviceInfo.TYPE_WIRED_HEADPHONES, AudioDeviceInfo.TYPE_WIRED_HEADSET,
        AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_USB_DEVICE -> "wired"
        else -> null
    }

    private fun isPrivateOutput(device: AudioDeviceInfo): Boolean =
        device.isSink && routeName(device) in setOf("wired", "bluetooth")

    private fun hasPrivateOutput() =
        manager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).any(::isPrivateOutput)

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
                if (snapshot.lost) onLoss()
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
        val connected = hasPrivateOutput()
        val options = available()
        if (verifyOutput.getAndSet(false) && output.isOutputLost(options, connected)) {
            return RouteSnapshot(owner, "", options, lost = true)
        }
        if (connected) {
            output.observeAccessory()
            if (automaticSpeaker) {
                automaticSpeaker = false
                clearAutomaticSpeaker()
            }
        }
        return RouteSnapshot(owner, current(), options)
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
        require(options.any { it.id == id })
        automaticSpeaker = false
        if (focus != null && callActive) {
            applyCommunicationRoute(id)
        }
        output.select(id, id == "auto" && hasPrivateOutput())
        updates.trySend(Unit)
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
                if (focus === request && reason < 0) onLoss()
            }, mainHandler).build()
        previousMode = manager.mode
        if (Build.VERSION.SDK_INT < 31) previousSpeaker = manager.isSpeakerphoneOn
        check(manager.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        focus = request
        verifyOutput.set(false)
        try {
            val callback = object : AudioDeviceCallback() {
                override fun onAudioDevicesAdded(added: Array<out AudioDeviceInfo>) {
                    if (focus === request) updates.trySend(Unit)
                }

                override fun onAudioDevicesRemoved(removed: Array<out AudioDeviceInfo>) {
                    if (focus !== request) return
                    val privateRemoved = removed.any(::isPrivateOutput)
                    if (!callActive) {
                        if (privateRemoved) onLoss()
                        return
                    }
                    if (privateRemoved) verifyOutput.set(true)
                    updates.trySend(Unit)
                }
            }
            deviceCallback = callback
            manager.registerAudioDeviceCallback(callback, mainHandler)
            callActive = forCall
            if (forCall) {
                manager.mode = AudioManager.MODE_IN_COMMUNICATION
                if (Build.VERSION.SDK_INT >= 31) {
                    val listener = AudioManager.OnCommunicationDeviceChangedListener {
                        if (focus === request) updates.trySend(Unit)
                    }
                    manager.addOnCommunicationDeviceChangedListener(mainExecutor, listener)
                    stopObservingDevice = { manager.removeOnCommunicationDeviceChangedListener(listener) }
                }
                val connected = hasPrivateOutput()
                val options = available()
                val choice = output.resume(options, connected)
                if (choice != null) applyCommunicationRoute(choice)
                else if (!connected) preferSpeaker()
                updates.trySend(Unit)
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
        verifyOutput.set(false)
        deviceCallback?.let { runCatching { manager.unregisterAudioDeviceCallback(it) } }
        deviceCallback = null
        runCatching { stopObservingDevice?.invoke() }
        stopObservingDevice = null
        if (callActive) {
            callActive = false
            automaticSpeaker = false
            restoreRoute()
            runCatching { manager.mode = previousMode }
        }
        runCatching { manager.abandonAudioFocusRequest(request) }
    }

    @Synchronized
    fun reset() {
        release()
        output = CallOutput()
    }
}
