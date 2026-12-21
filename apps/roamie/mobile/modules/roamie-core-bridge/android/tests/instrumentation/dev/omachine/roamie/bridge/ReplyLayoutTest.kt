// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Rect
import android.os.Build
import android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction
import androidx.test.platform.app.InstrumentationRegistry
import kotlin.math.abs
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test

/** Check the installed app on a disposable emulator, without persisting a screen or message. */
class ReplyLayoutTest {
    @Test fun listOnlyReplyUsesTheReadingColumn() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("listReply") == "1")
        check(Build.HARDWARE == "ranchu") { "This probe requires the Android emulator" }
        val automation = InstrumentationRegistry.getInstrumentation().uiAutomation
        automation.waitForIdle(300, 5_000)
        val root = checkNotNull(automation.rootInActiveWindow)
        check(root.packageName?.toString() == "dev.omachine.roamie")
        val reply = root.findAccessibilityNodeInfosByText("1. ").singleOrNull { node ->
            val label = node.contentDescription?.toString().orEmpty()
            val hasMenu = node.actionList.any { it.id == AccessibilityAction.ACTION_LONG_CLICK.id }
            node.isVisibleToUser && hasMenu && label.startsWith("1. ") &&
                label.contains("\n2. ") && label.contains("\n3. ")
        }
        checkNotNull(reply) { "Open one three-item numbered reply without an introductory paragraph" }
        val column = Rect().also { root.getBoundsInScreen(it) }
        val area = Rect().also { reply.getBoundsInScreen(it) }
        assertTrue("List collapsed to its markers", area.width() >= column.width() * 3 / 4)

        // A full-width touch target alone cannot guarantee that Yoga gave the
        // nested text a width. Look for glyph edges well past the number column.
        val screen = checkNotNull(automation.takeScreenshot())
        try {
            val pixels = screen.copy(Bitmap.Config.ARGB_8888, false)
            try {
                assertTrue("Reply is outside the screen", area.intersect(0, 0, pixels.width, pixels.height))
                assertTrue("Body did not render", hasTextInMiddle(pixels, area))
            } finally {
                pixels.recycle()
            }
        } finally {
            screen.recycle()
        }
    }

    private fun hasTextInMiddle(pixels: Bitmap, area: Rect): Boolean {
        val width = area.width() / 3
        val line = IntArray(width)
        var edges = 0
        for (y in area.top until area.bottom) {
            pixels.getPixels(line, 0, width, area.left + width, y, width, 1)
            for (x in 1 until width) {
                if (abs(Color.green(line[x]) - Color.green(line[x - 1])) >= 64) edges++
            }
            if (edges >= width) return true
        }
        return false
    }
}
