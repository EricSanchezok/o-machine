// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.Manifest
import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.AccessibilityServiceInfo
import android.content.pm.PackageManager
import android.graphics.Rect
import android.os.Build
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.view.InputDevice
import android.view.MotionEvent
import android.view.accessibility.AccessibilityNodeInfo
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test

private const val ROAMIE_PACKAGE = "dev.omachine.roamie"

/**
 * Opt in only on a muted emulator with a disposable full pairing, microphone permission
 * and an empty composer. This exercises the foreground APK, including the RN responder.
 */
class RecordingGesturesTest {
    private val automation by lazy { InstrumentationRegistry.getInstrumentation().uiAutomation }

    @Before fun requireDisposableComposer() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("recordingGestures") == "1")
        check(Build.HARDWARE == "ranchu") { "This probe requires the Android emulator" }
        // Library instrumentation runs in the probe APK, separately from the installed app.
        val packages = InstrumentationRegistry.getInstrumentation().context.packageManager
        val permission = packages.checkPermission(Manifest.permission.RECORD_AUDIO, ROAMIE_PACKAGE)
        check(permission == PackageManager.PERMISSION_GRANTED) {
            "Grant microphone access to Roamie, then return to an empty composer"
        }
        automation.serviceInfo = automation.serviceInfo.apply {
            flags = flags or AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS
        }
        await("Open an empty, ready composer") { find("recording-control")?.isEnabled == true }
        assertFalse(microphoneActive())
    }

    @Test fun muteAndLosingForegroundCloseTheCallMicrophone() {
        tap("voice-chat")
        await("Could not enter voice chat") { find("start-call")?.isEnabled == true }
        tap("start-call")
        await("The first input frame never reached the call") {
            find("call-microphone") != null && find("call-mute")?.isEnabled == true && microphoneActive()
        }
        tap("call-mute")
        await("Muting left capture open") {
            find("call-microphone") == null && find("call-mute")?.isEnabled == true && !microphoneActive()
        }
        tap("call-mute")
        await("Unmuting did not restore input") { find("call-microphone") != null && microphoneActive() }
        tap("collapse-call")
        await("Collapsing a foreground call ended capture") {
            find("voice-chat")?.isEnabled == true && microphoneActive()
        }
        tap("voice-chat")
        await("Returning to the call lost its microphone") {
            find("end-call")?.isEnabled == true && find("call-microphone") != null && microphoneActive()
        }
        check(automation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_HOME))
        await("The call kept recording in the background") { !microphoneActive() }
        shellOutput("am start -W -n dev.omachine.roamie/.MainActivity")
        await("Returning to the app left a call open") {
            find("roamie_task_cover") == null && (find("start-call") != null || find("recording-control") != null)
        }
        assertFalse("Resuming the app reopened the call microphone", microphoneActive())
        if (find("start-call") != null) tap("collapse-call")
        await("Return to an empty composer") { find("recording-control")?.isEnabled == true }
    }

    @Test fun cancelAndReleaseDoNotLeaveAnOpenMicrophone() {
        // Keep the hangup control reachable while Android changes audio routes.
        tap("voice-chat")
        await("Could not enter voice chat") { find("start-call")?.isEnabled == true }
        tap("start-call")
        await("Hangup was unavailable during preparation") { find("end-call")?.isEnabled == true }
        tap("end-call")
        await("Hangup waited for the platform route timeout", 2_500) {
            find("recording-control")?.isEnabled == true && !microphoneActive()
        }

        // One timestamp must identify the entire gesture, including ACTION_CANCEL.
        // Separate adb input motionevent commands cannot preserve it.
        hold(slide = false)
        hold(slide = true)

        tap("recording-control")
        await("Tap recording did not open") { find("cancel-recording")?.isEnabled == true && microphoneActive() }
        assertFalse("Silence cannot be sent", checkNotNull(find("send-recording")).isEnabled)
        tap("cancel-recording")
        await("Tap recording still active") { find("recording-control")?.isEnabled == true && !microphoneActive() }

        if (InstrumentationRegistry.getArguments().getString("recordingLimit") == "1") {
            tap("recording-control")
            await("The microphone did not reopen") { microphoneActive() }
            await("Countdown did not appear", 35_000) { find("recording-countdown") != null }
            await("Capture did not close at its limit", 15_000) {
                find("recording-finished") != null && !microphoneActive()
            }
            assertFalse("The full but silent clip cannot be sent", checkNotNull(find("send-recording")).isEnabled)
            tap("cancel-recording")
            await("Could not discard the stopped clip") { find("recording-control")?.isEnabled == true }
        }

        // Go straight to Overview. Going Home first would also pause the Activity
        // and hide the regression on launchers which keep the task alive.
        tap("recording-control")
        await("Second recording did not start") { find("cancel-recording") != null && microphoneActive() }
        check(automation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_RECENTS))
        await("Overview left the microphone open") { !microphoneActive() }
        shellOutput("am start -W -n dev.omachine.roamie/.MainActivity")
        await("Returning from Overview did not close the interrupted recording") {
            find("roamie_task_cover") == null && find("recording-control")?.isEnabled == true &&
                find("cancel-recording") == null
        }
        assertFalse("Resuming the app reopened the microphone", microphoneActive())
    }

    private fun hold(slide: Boolean) {
        val bounds = bounds("recording-control")
        val down = SystemClock.uptimeMillis()
        var y = bounds.centerY()
        var release = MotionEvent.ACTION_CANCEL
        inject(down, MotionEvent.ACTION_DOWN, bounds.centerX(), y)
        try {
            await("Press did not start recording") { find("send-on-release") != null && microphoneActive() }
            if (slide) {
                y -= bounds.height() * 2
                inject(down, MotionEvent.ACTION_MOVE, bounds.centerX(), y)
                await("Slide did not select cancellation") { find("cancel-on-release") != null }
                release = MotionEvent.ACTION_UP
            }
        } finally {
            inject(down, release, bounds.centerX(), y)
        }
        await("Recording survived cancellation") {
            find("send-on-release") == null && find("cancel-on-release") == null &&
                find("recording-control") != null && !microphoneActive()
        }
    }

    private fun tap(id: String) {
        val target = bounds(id)
        val down = SystemClock.uptimeMillis()
        inject(down, MotionEvent.ACTION_DOWN, target.centerX(), target.centerY())
        SystemClock.sleep(60)
        inject(down, MotionEvent.ACTION_UP, target.centerX(), target.centerY())
    }

    private fun inject(down: Long, action: Int, x: Int, y: Int) {
        val event = MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, x.toFloat(), y.toFloat(), 0)
        try {
            event.source = InputDevice.SOURCE_TOUCHSCREEN
            check(automation.injectInputEvent(event, true)) { "Gesture rejected" }
        } finally { event.recycle() }
    }

    private fun microphoneActive(): Boolean {
        // Oreo records only the last access time in AppOps. On the otherwise
        // silent test emulator, check the audio policy's active inputs instead.
        if (Build.VERSION.SDK_INT < 28) {
            val policy = shellOutput("dumpsys media.audio_policy")
            check("Inputs dump:" in policy) { "Audio policy unavailable" }
            return Regex("active count: [1-9]").containsMatchIn(policy.substringAfter("Inputs dump:"))
        }
        val status = shellOutput("cmd appops get $ROAMIE_PACKAGE RECORD_AUDIO")
        check("RECORD_AUDIO:" in status) { "Microphone permission unavailable" }
        return "(running)" in status
    }

    private fun shellOutput(command: String): String {
        val output = automation.executeShellCommand(command)
        return ParcelFileDescriptor.AutoCloseInputStream(output).bufferedReader().use { it.readText() }
    }

    private fun bounds(id: String): Rect {
        val node = checkNotNull(find(id)) { "Missing $id" }
        check(node.isEnabled) { "$id disabled" }
        return Rect().also { node.getBoundsInScreen(it) }
    }

    private fun find(id: String, node: AccessibilityNodeInfo? = automation.rootInActiveWindow): AccessibilityNodeInfo? {
        if (node == null || node.packageName?.toString() != ROAMIE_PACKAGE) return null
        if (node.viewIdResourceName?.substringAfterLast('/') == id && node.isVisibleToUser) return node
        for (index in 0 until node.childCount) find(id, node.getChild(index))?.let { return it }
        return null
    }

    private fun await(message: String, timeout: Long = 7_000, condition: () -> Boolean) {
        val deadline = SystemClock.uptimeMillis() + timeout
        while (!condition()) {
            assertTrue(message, SystemClock.uptimeMillis() < deadline)
            SystemClock.sleep(70)
        }
    }
}
