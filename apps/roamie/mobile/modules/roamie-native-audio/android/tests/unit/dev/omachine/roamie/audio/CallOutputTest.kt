// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.audio

import android.media.AudioDeviceInfo
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class CallOutputTest {
    private val builtIn = listOf(AudioRoute("1", "speaker"), AudioRoute("auto", "auto"))
    private val connected = builtIn + AudioRoute("2", "wired")

    @Test fun mediaOnlyOutputsDoNotChangeTheLegacyCallRoute() {
        assertFalse(supportsLegacyCalls(AudioDeviceInfo.TYPE_BLUETOOTH_A2DP))
        assertFalse(supportsLegacyCalls(AudioDeviceInfo.TYPE_BLE_SPEAKER))
        assertFalse(supportsLegacyCalls(AudioDeviceInfo.TYPE_USB_DEVICE))
        assertTrue(supportsLegacyCalls(AudioDeviceInfo.TYPE_BLUETOOTH_SCO))
        assertTrue(supportsLegacyCalls(AudioDeviceInfo.TYPE_WIRED_HEADPHONES))
        assertTrue(supportsLegacyCalls(AudioDeviceInfo.TYPE_USB_HEADSET))
    }

    @Test fun thePlayerMustConfirmTheRequestedDeviceBeforeReleasingSpeech() {
        val call = CallOutput()
        val speaker = builtIn.first()
        val receiver = AudioRoute("3", "earpiece")
        val wired = connected.last()
        assertTrue(call.accepts(speaker))
        assertFalse(call.accepts(receiver))
        call.select(receiver.id, false)
        assertTrue(call.accepts(receiver))
        assertFalse(call.accepts(speaker))
        call.select(wired.id, true)
        assertFalse(call.accepts(speaker))
        assertFalse(call.accepts(AudioRoute("4", "wired")))
        assertTrue(call.accepts(wired))
    }

    @Test fun automaticRecoveryNeverGuessesBetweenAccessoriesOrOverridesASelection() {
        val call = CallOutput()
        assertEquals(builtIn.first(), call.recoveryTarget(builtIn))
        call.observeAccessory()
        assertNull(call.recoveryTarget(builtIn))
        assertEquals(connected.last(), call.recoveryTarget(connected))
        assertNull(call.recoveryTarget(connected + AudioRoute("3", "bluetooth")))
        call.select(connected.last().id, true)
        assertNull(call.recoveryTarget(connected))
        call.select("auto", false)
        assertFalse(call.accepts(AudioRoute("4", "unknown")))
    }

    @Test fun privateListeningRequiresAPrivateRouteUntilExplicitSpeakerSelection() {
        val call = CallOutput()
        val speaker = builtIn.first()
        call.observeAccessory()
        assertFalse(call.accepts(speaker))
        assertFalse(call.accepts(AudioRoute("3", "earpiece")))
        assertTrue(call.accepts(connected.last()))
        assertTrue(call.accepts(AudioRoute("4", "bluetooth")))
        call.select(speaker.id, true)
        assertTrue(call.accepts(speaker))
        assertFalse(call.accepts(connected.last()))
    }

    @Test fun anAccessoryLostBetweenUtterancesNeverBecomesSpeakerPlayback() {
        val call = CallOutput()
        assertNull(call.resume(connected, true))
        assertNull(call.resume(connected, true))
        assertTrue(call.isOutputLost(builtIn, false))
        assertFailsWith<CallOutputLost> { call.resume(builtIn, false) }
        assertNull(CallOutput().resume(builtIn, false))
    }

    @Test fun anAccessoryAddedMidCallAlsoSurvivesFocusRelease() {
        val call = CallOutput()
        assertNull(call.resume(builtIn, false))
        call.observeAccessory()
        assertTrue(call.isOutputLost(builtIn, false))
        assertFailsWith<CallOutputLost> { call.resume(builtIn, false) }
        call.select("auto", true)
        assertFailsWith<CallOutputLost> { call.resume(builtIn, false) }
    }

    @Test fun selectedDevicesMustRemainAvailableUnlessTheUserChangesOutput() {
        val call = CallOutput()
        call.select("2", true)
        assertEquals("2", call.resume(connected, true))
        assertFalse(call.isOutputLost(connected, true))
        val differentHeadset = builtIn + AudioRoute("3", "bluetooth")
        assertTrue(call.isOutputLost(differentHeadset, true))
        assertFailsWith<CallOutputLost> { call.resume(differentHeadset, true) }
        call.select("1", true)
        call.observeAccessory()
        assertFalse(call.isOutputLost(builtIn, false))
        assertEquals("1", call.resume(builtIn, false))
    }
}
