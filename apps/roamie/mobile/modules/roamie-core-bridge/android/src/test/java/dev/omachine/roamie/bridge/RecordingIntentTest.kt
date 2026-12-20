// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RecordingIntentTest {
    @Test
    fun staleReleaseCannotReopenOrCancelALaterRecording() {
        val intent = RecordingIntent()
        intent.update("old", true)
        intent.update("old", false)
        assertFalse(intent.isRequested("old"))
        intent.update("next", true)
        intent.update("old", false)
        assertTrue(intent.isRequested("next"))
        assertFalse(intent.isRequested("old"))
        assertNull(intent.clear("old"))
        assertTrue(intent.isRequested("next"))
        assertEquals("next", intent.clear("next"))
        assertNull(intent.clear())
        assertFalse(intent.isRequested("next"))
    }
}
