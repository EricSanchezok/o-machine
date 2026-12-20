// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull

class AudioTurnTest {
    @Test fun aShortInterruptionEndsOnceOnTheNewOperation() {
        val turn = AudioTurn("session", "playback")
        turn.interrupted = true
        assertNull(turn.endCapture())
        assertEquals("recording", turn.adoptCapture("recording")?.operationId)
        assertNull(turn.endCapture())
        assertFailsWith<IllegalStateException> { turn.adoptCapture("another") }
    }

    @Test fun aLongInterruptionEndsAfterAdoption() {
        val turn = AudioTurn("session", "playback")
        turn.interrupted = true
        assertNull(turn.adoptCapture("recording"))
        assertEquals("recording", turn.endCapture()?.operationId)
        assertNull(turn.endCapture())
    }

    @Test fun aNormalRecordingEndsWithoutPlayback() {
        val turn = AudioTurn("session", "recording")
        assertEquals("recording", turn.endCapture()?.operationId)
        assertNull(turn.endCapture())
    }
}
