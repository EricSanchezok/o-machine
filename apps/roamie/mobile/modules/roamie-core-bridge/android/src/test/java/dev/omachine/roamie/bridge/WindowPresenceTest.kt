// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class WindowPresenceTest {
    @Test fun sidePanelAndPausedSplitPaneStayVisibleButCannotStartPermissionGestures() {
        assertEquals(WindowAccess.INTERACTIVE, WindowAccess.resolve(true, true, true, true))
        assertEquals(WindowAccess.VISIBLE, WindowAccess.resolve(true, true, true, false))
        assertEquals(WindowAccess.VISIBLE, WindowAccess.resolve(true, true, false, false))
        assertEquals(WindowAccess.VISIBLE, WindowAccess.resolve(true, true, false, true))
    }

    @Test fun liveOverviewCanKeepTheActivityResumed() {
        assertEquals(WindowAccess.HIDDEN, WindowAccess.resolve(true, true, true, true, covered = true))
        assertEquals(WindowAccess.HIDDEN, WindowAccess.resolve(true, true, true, false, covered = true))
    }

    @Test fun homeReleasesForegroundBeforeTheLauncherAnimationStopsTheActivity() {
        assertTrue(WindowAccess.isLauncherExit("homekey"))
        assertTrue(WindowAccess.isLauncherExit("recentapps"))
        assertFalse(WindowAccess.isLauncherExit("assist"))
        assertFalse(WindowAccess.isLauncherExit(null))
        assertEquals(WindowAccess.HIDDEN, WindowAccess.resolve(true, true, false, false, covered = true))
    }

    @Test fun homeAndLockOverrideStaleFocus() {
        assertEquals(WindowAccess.HIDDEN, WindowAccess.resolve(false, true, true, true))
        assertEquals(WindowAccess.HIDDEN, WindowAccess.resolve(true, false, true, true))
    }
}
