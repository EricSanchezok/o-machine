// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Intent
import android.content.res.Configuration
import android.os.Bundle
import android.view.View
import android.view.ViewGroup
import androidx.lifecycle.Lifecycle
import androidx.test.core.app.ActivityScenario
import androidx.test.runner.lifecycle.ActivityLifecycleCallback
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import com.facebook.react.ReactActivity
import com.facebook.react.ReactActivityDelegate
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.o_machine_roamie_ffi.ApplicationState

/** Exercise the real Android activity and task lifecycle without loading a JS bundle. */
class ConversationTestActivity : ReactActivity() {
    override fun createReactActivityDelegate() = object : ReactActivityDelegate(this, null) {
        override fun onCreate(savedInstanceState: Bundle?) = Unit
        override fun onResume() = Unit
        override fun onPause() = Unit
        override fun onDestroy() = Unit
        override fun onWindowFocusChanged(hasFocus: Boolean) = Unit
        override fun onUserLeaveHint() = Unit
        override fun onConfigurationChanged(newConfig: Configuration) = Unit
    }
}

class ConversationTaskTest {
    @Test fun permissionPromptCanReturnButANewForegroundCannotConsumeItsResult() {
        ActivityScenario.launch(ConversationTestActivity::class.java).use { scenario ->
            lateinit var activity: ConversationTestActivity
            scenario.onActivity { activity = it }
            runBlocking {
                withContext(Dispatchers.Main) {
                    val changes = mutableListOf<ApplicationState>()
                    val window = WindowPresence { changes.add(it) }
                    window.attach(activity)
                    try {
                        window.guardPermissionRequest(waitForLaunch = true) { activity.onUserLeaveHint() }
                        assertEquals(listOf(ApplicationState.FOREGROUND), changes)
                        val cancelled = runCatching {
                            window.guardPermissionRequest {
                                window.onStop(activity)
                                window.onStart(activity)
                                window.onResume(activity)
                            }
                        }.exceptionOrNull()
                        assertEquals("operation_cancelled", (cancelled as? HostFailure)?.code)
                        assertEquals(ApplicationState.FOREGROUND, changes.last())
                        val root = activity.window.decorView as ViewGroup
                        val content = root.getChildAt(0)
                        val original = content.importantForAccessibility
                        activity.onUserLeaveHint()
                        assertEquals(ApplicationState.BACKGROUND, changes.last())
                        assertTrue(root.findViewById<View>(R.id.roamie_task_cover) != null)
                        assertEquals(View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS,
                            content.importantForAccessibility)

                        // The launcher can return while the same window retains focus.
                        window.onPause(activity)
                        window.onResume(activity)
                        assertEquals(ApplicationState.FOREGROUND, changes.last())
                        assertTrue(root.findViewById<View>(R.id.roamie_task_cover) == null)
                        assertEquals(original, content.importantForAccessibility)

                        suspend fun awaitNextAnimationFrame() {
                            val frame = CompletableDeferred<Unit>()
                            root.postOnAnimation { frame.complete(Unit) }
                            withTimeout(3_000) { frame.await() }
                        }

                        // Case A: ACTION_CLOSE_SYSTEM_DIALOGS arrives before onResume.
                        window.onLauncherExit("recentapps")
                        assertEquals(ApplicationState.BACKGROUND, changes.last())
                        assertTrue(root.findViewById<View>(R.id.roamie_task_cover) != null)
                        window.onPause(activity)
                        window.onResume(activity)
                        awaitNextAnimationFrame()
                        assertEquals(ApplicationState.FOREGROUND, changes.last())
                        assertTrue(root.findViewById<View>(R.id.roamie_task_cover) == null)

                        // Case B: ACTION_CLOSE_SYSTEM_DIALOGS is queued behind onResume.
                        window.onPause(activity)
                        window.onResume(activity)
                        window.onLauncherExit("recentapps")
                        assertEquals(ApplicationState.BACKGROUND, changes.last())
                        assertTrue(root.findViewById<View>(R.id.roamie_task_cover) != null)
                        awaitNextAnimationFrame()
                        assertEquals(ApplicationState.FOREGROUND, changes.last())
                        assertTrue(root.findViewById<View>(R.id.roamie_task_cover) == null)
                        assertEquals(original, content.importantForAccessibility)
                    } finally {
                        window.detach()
                    }
                }
            }
        }
    }

    @Test fun restoringAnotherTaskNeverResumesASecondHost() {
        val monitor = ActivityLifecycleMonitorRegistry.getInstance()
        val duplicateClosed = CountDownLatch(1)
        val duplicateResumed = AtomicBoolean()
        val observer = ActivityLifecycleCallback { activity, stage ->
            if (activity is ConversationTestActivity && activity.intent.getBooleanExtra("duplicate", false)) {
                if (stage == Stage.RESUMED) duplicateResumed.set(true)
                if (stage == Stage.DESTROYED) duplicateClosed.countDown()
            }
        }
        monitor.addLifecycleCallback(observer)
        try {
            ActivityScenario.launch(ConversationTestActivity::class.java).use { owner ->
                owner.onActivity {
                    it.startActivity(Intent(it, ConversationTestActivity::class.java)
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_MULTIPLE_TASK)
                        .putExtra("duplicate", true))
                }
                assertTrue(duplicateClosed.await(5, TimeUnit.SECONDS))
                assertFalse(duplicateResumed.get())
                owner.moveToState(Lifecycle.State.RESUMED)
                owner.onActivity { assertFalse(it.isFinishing) }
            }
            ActivityScenario.launch(ConversationTestActivity::class.java).use {
                assertEquals(Lifecycle.State.RESUMED, it.state)
            }
        } finally {
            monitor.removeLifecycleCallback(observer)
        }
    }
}
