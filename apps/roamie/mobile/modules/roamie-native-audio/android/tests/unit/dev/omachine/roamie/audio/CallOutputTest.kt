// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.audio

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull

class CallOutputTest {
    private val builtIn = listOf(AudioRoute("1", "speaker"), AudioRoute("auto", "auto"))
    private val connected = builtIn + AudioRoute("2", "wired")

    @Test fun anAccessoryLostBetweenUtterancesNeverBecomesSpeakerPlayback() {
        val call = CallOutput()
        assertNull(call.resume(connected, true))
        assertNull(call.resume(connected, true))
        assertFailsWith<CallOutputLost> { call.resume(builtIn, false) }
        assertNull(CallOutput().resume(builtIn, false))
    }

    @Test fun anAccessoryAddedMidCallAlsoSurvivesFocusRelease() {
        val call = CallOutput()
        assertNull(call.resume(builtIn, false))
        call.observeAccessory()
        assertFailsWith<CallOutputLost> { call.resume(builtIn, false) }
        call.select("auto", true)
        assertFailsWith<CallOutputLost> { call.resume(builtIn, false) }
    }

    @Test fun selectedDevicesMustRemainAvailableUnlessTheUserChangesOutput() {
        val call = CallOutput()
        call.select("2", true)
        assertEquals("2", call.resume(connected, true))
        val differentHeadset = builtIn + AudioRoute("3", "bluetooth")
        assertFailsWith<CallOutputLost> { call.resume(differentHeadset, true) }
        call.select("1", true)
        call.observeAccessory()
        assertEquals("1", call.resume(builtIn, false))
    }
}
