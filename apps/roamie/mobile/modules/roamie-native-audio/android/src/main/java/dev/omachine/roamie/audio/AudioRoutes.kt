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

data class AudioRoute(val id: String, val kind: String)

/** Own focus for exactly one listening or playout interval. A focus gain never restarts input. */
class AudioRoutes(context: Context, private val onLoss: () -> Unit, private val onChange: () -> Unit) {
    private val manager = checkNotNull(context.getSystemService(AudioManager::class.java))
    private val handler = Handler(Looper.getMainLooper())
    @Volatile private var focus: AudioFocusRequest? = null
    @Volatile private var callActive = false
    @Volatile private var automaticSpeaker = false
    private var previousMode = AudioManager.MODE_NORMAL
    private var previousSpeaker = false
    private var preferred: String? = null
    private val changes = object : AudioDeviceCallback() {
        override fun onAudioDevicesAdded(added: Array<out AudioDeviceInfo>) {
            if (focus == null) return
            if (automaticSpeaker && added.any(::isPrivateOutput)) {
                automaticSpeaker = false
                restoreRoute()
            }
            onChange()
        }

        override fun onAudioDevicesRemoved(removed: Array<out AudioDeviceInfo>) {
            if (focus == null) return
            if (removed.any(::isPrivateOutput)) onLoss() else onChange()
        }
    }

    private fun kind(device: AudioDeviceInfo): String? = when (device.type) {
        AudioDeviceInfo.TYPE_BUILTIN_SPEAKER -> "speaker"
        AudioDeviceInfo.TYPE_BUILTIN_EARPIECE -> "earpiece"
        AudioDeviceInfo.TYPE_BLUETOOTH_A2DP, AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_BLE_HEADSET,
        AudioDeviceInfo.TYPE_BLE_SPEAKER, AudioDeviceInfo.TYPE_HEARING_AID -> "bluetooth"
        AudioDeviceInfo.TYPE_WIRED_HEADPHONES, AudioDeviceInfo.TYPE_WIRED_HEADSET,
        AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_USB_DEVICE -> "wired"
        else -> null
    }

    private fun isPrivateOutput(device: AudioDeviceInfo): Boolean =
        device.isSink && kind(device) in setOf("wired", "bluetooth")

    @Suppress("DEPRECATION")
    fun available(): List<AudioRoute> {
        if (Build.VERSION.SDK_INT >= 31) {
            return manager.availableCommunicationDevices.mapNotNull { device ->
                kind(device)?.let { AudioRoute(device.id.toString(), it) }
            }
        }
        return listOf(AudioRoute("auto", "auto"), AudioRoute("speaker", "speaker"))
    }

    @Suppress("DEPRECATION")
    fun current(): String = if (Build.VERSION.SDK_INT >= 31) {
        manager.communicationDevice?.id?.toString() ?: "auto"
    } else if (manager.isSpeakerphoneOn) "speaker" else "auto"

    @Suppress("DEPRECATION")
    fun select(id: String) {
        require(available().any { it.id == id })
        automaticSpeaker = false
        if (focus != null && callActive) {
            if (Build.VERSION.SDK_INT >= 31) {
                val target = manager.availableCommunicationDevices.first { it.id.toString() == id }
                check(manager.setCommunicationDevice(target))
            } else {
                manager.isSpeakerphoneOn = id == "speaker"
            }
            handler.postDelayed({ if (focus != null) onChange() }, 300)
        }
        preferred = id
        onChange()
    }

    @Suppress("DEPRECATION")
    fun acquire(forCall: Boolean) {
        if (focus != null) return
        lateinit var request: AudioFocusRequest
        request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
            .setAudioAttributes(speechAttributes(forCall))
            .setWillPauseWhenDucked(true)
            .setOnAudioFocusChangeListener({ reason ->
                if (focus === request && reason < 0) onLoss()
            }, handler).build()
        previousMode = manager.mode
        previousSpeaker = manager.isSpeakerphoneOn
        check(manager.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        focus = request
        try {
            callActive = forCall
            if (forCall) {
                manager.mode = AudioManager.MODE_IN_COMMUNICATION
                val choice = preferred?.takeIf { id -> available().any { it.id == id } }
                if (choice != null) select(choice) else preferSpeakerIfAlone()
            }
            manager.registerAudioDeviceCallback(changes, handler)
            onChange()
        } catch (failure: Exception) {
            release()
            throw failure
        }
    }

    @Suppress("DEPRECATION")
    private fun preferSpeakerIfAlone() {
        if (manager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).any(::isPrivateOutput)) return
        if (Build.VERSION.SDK_INT >= 31) {
            val speaker = manager.availableCommunicationDevices.firstOrNull { kind(it) == "speaker" }
            if (speaker != null) automaticSpeaker = manager.setCommunicationDevice(speaker)
        } else {
            manager.isSpeakerphoneOn = true
            automaticSpeaker = true
        }
    }

    @Suppress("DEPRECATION")
    private fun restoreRoute() {
        runCatching {
            if (Build.VERSION.SDK_INT >= 31) manager.clearCommunicationDevice()
            else manager.isSpeakerphoneOn = previousSpeaker
        }
    }

    fun release() {
        val request = focus ?: return
        focus = null
        runCatching { manager.unregisterAudioDeviceCallback(changes) }
        if (callActive) {
            callActive = false
            automaticSpeaker = false
            restoreRoute()
            runCatching { manager.mode = previousMode }
        }
        runCatching { manager.abandonAudioFocusRequest(request) }
    }

    fun reset() {
        release()
        preferred = null
    }
}
