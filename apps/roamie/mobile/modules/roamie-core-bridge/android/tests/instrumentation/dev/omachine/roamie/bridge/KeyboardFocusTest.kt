// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.accessibilityservice.AccessibilityServiceInfo
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Rect
import android.os.Build
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.accessibility.AccessibilityNodeInfo
import androidx.test.platform.app.InstrumentationRegistry
import kotlin.math.abs
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test

/** Visit the drawer from a resting conversation without selecting any destination. */
class KeyboardFocusTest {
    private val automation by lazy { InstrumentationRegistry.getInstrumentation().uiAutomation }

    @Test fun keyboardFocusTintsTheButtonWithoutPaintingTheTouchRectangle() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("keyboardFocus") == "1")
        check(Build.HARDWARE == "ranchu") { "This probe requires the Android emulator" }
        automation.serviceInfo = automation.serviceInfo.apply {
            flags = flags or AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS or
                AccessibilityServiceInfo.FLAG_INCLUDE_NOT_IMPORTANT_VIEWS
        }
        automation.waitForIdle(350, 5_000)
        val root = checkNotNull(automation.rootInActiveWindow)
        check(root.packageName?.toString() == "dev.omachine.roamie")
        check(root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT) == null) {
            "Tap blank space in the main conversation before starting"
        }
        val initial = screen()
        try {
            key(KeyEvent.KEYCODE_TAB)
            // Tab leaves touch mode. Android may start at the previous selection.
            val menu = checkNotNull(menuButton(automation.rootInActiveWindow))
            if (!menu.isFocused) check(menu.performAction(AccessibilityNodeInfo.ACTION_FOCUS))
            automation.waitForIdle(550, 5_000)
            val button = checkNotNull(automation.rootInActiveWindow.findFocus(AccessibilityNodeInfo.FOCUS_INPUT))
            check(button.viewIdResourceName == "menu") { "Main menu did not receive keyboard focus" }
            val area = Rect().also { button.getBoundsInScreen(it) }
            val focused = awaitFocusTint(initial, area)
            try {
                // A square fallback also changes pixels inside the corners, outside the circle.
                val inset = area.width() / 16
                val corners = listOf(area.left + inset, area.right - inset).flatMap { x ->
                    listOf(area.top + inset, area.bottom - inset).map { y ->
                        colorDifference(initial.getPixel(x, y), focused.getPixel(x, y))
                    }
                }
                assertTrue("Focus painted the touch rectangle", corners.all { it <= 4 })
            } finally {
                focused.recycle()
            }
        } finally {
            initial.recycle()
        }
        key(KeyEvent.KEYCODE_ENTER)
        try {
            automation.waitForIdle(500, 5_000)
            repeat(5) {
                key(KeyEvent.KEYCODE_TAB)
                automation.waitForIdle(100, 2_000)
                val focused = checkNotNull(automation.rootInActiveWindow.findFocus(AccessibilityNodeInfo.FOCUS_INPUT))
                check(focused.packageName?.toString() == "dev.omachine.roamie")
                assertTrue("Tab reached a hidden ${focused.className}", focused.isImportantForAccessibility)
                check(focused.viewIdResourceName != "menu") { "Tab returned to the covered conversation" }
            }
        } finally {
            key(KeyEvent.KEYCODE_BACK)
        }
    }

    private fun key(code: Int) {
        val down = SystemClock.uptimeMillis()
        for (action in listOf(KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP)) {
            val event = KeyEvent(
                down, SystemClock.uptimeMillis(), action, code, 0, 0,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD,
            )
            check(automation.injectInputEvent(event, true)) { "Key was not delivered" }
        }
    }

    private fun menuButton(node: AccessibilityNodeInfo?): AccessibilityNodeInfo? {
        if (node == null || node.packageName?.toString() != "dev.omachine.roamie") return null
        if (node.viewIdResourceName == "menu" && node.isVisibleToUser) return node
        for (index in 0 until node.childCount) menuButton(node.getChild(index))?.let { return it }
        return null
    }

    private fun awaitFocusTint(initial: Bitmap, area: Rect): Bitmap {
        // Accessibility can report focus before React paints the next frame.
        // Sample inside the button face, away from the icon and its shadow.
        val x = area.centerX()
        val y = area.top + area.height() / 5
        val deadline = SystemClock.uptimeMillis() + 2_000
        do {
            val frame = screen()
            if (colorDifference(initial.getPixel(x, y), frame.getPixel(x, y)) > 10) return frame
            frame.recycle()
            SystemClock.sleep(50)
        } while (SystemClock.uptimeMillis() < deadline)
        throw AssertionError("Keyboard focus was invisible")
    }

    private fun screen(): Bitmap {
        val screenshot = checkNotNull(automation.takeScreenshot())
        return try {
            screenshot.copy(Bitmap.Config.ARGB_8888, false)
        } finally {
            screenshot.recycle()
        }
    }

    private fun colorDifference(before: Int, after: Int) = maxOf(
        abs(Color.red(before) - Color.red(after)),
        abs(Color.green(before) - Color.green(after)),
        abs(Color.blue(before) - Color.blue(after)),
    )
}
