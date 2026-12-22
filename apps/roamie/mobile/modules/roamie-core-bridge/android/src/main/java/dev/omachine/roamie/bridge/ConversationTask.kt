// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Activity
import android.app.ActivityManager
import android.app.Application
import android.content.Context
import android.os.Build
import android.os.Bundle
import android.view.WindowManager.LayoutParams
import androidx.lifecycle.Lifecycle
import androidx.startup.Initializer
import com.facebook.react.ReactActivity

/**
 * A launcher can revive a second task from Recents despite singleTask. React Native
 * has one current Activity per host and rejects onPause from another instance.
 * Enforce ownership before onResume, including when the JS runtime is still starting.
 */
class ConversationTask : Initializer<Unit>, Application.ActivityLifecycleCallbacks {
    private var owner: ReactActivity? = null

    override fun create(context: Context) {
        (context.applicationContext as Application).registerActivityLifecycleCallbacks(this)
    }

    override fun dependencies(): List<Class<out Initializer<*>>> = emptyList()

    override fun onActivityCreated(activity: Activity, state: Bundle?) {
        if (activity !is ReactActivity) return
        val current = owner
        if (current == null || current.isFinishing || current.isDestroyed || current.isChangingConfigurations) {
            owner = activity
            return
        }

        // Never let a duplicate window become a second reader of the same session.
        activity.window.addFlags(LayoutParams.FLAG_SECURE)
        if (current.taskId == activity.taskId) {
            activity.finish()
            return
        }
        if (!current.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) {
            try {
                val tasks = activity.getSystemService(ActivityManager::class.java).appTasks
                @Suppress("DEPRECATION")
                tasks.firstOrNull {
                    val info = it.taskInfo
                    (if (Build.VERSION.SDK_INT >= 29) info.taskId else info.id) == current.taskId
                }?.moveToFront()
            } catch (_: IllegalArgumentException) {
                // The task was removed while enumerating Recents.
            } catch (_: SecurityException) {
                // Some launchers prohibit reordering. Still retire the duplicate.
            }
        }
        activity.finishAndRemoveTask()
    }

    override fun onActivityDestroyed(activity: Activity) {
        if (owner === activity) owner = null
    }

    override fun onActivityStarted(activity: Activity) = Unit
    override fun onActivityResumed(activity: Activity) = Unit
    override fun onActivityPaused(activity: Activity) = Unit
    override fun onActivityStopped(activity: Activity) = Unit
    override fun onActivitySaveInstanceState(activity: Activity, state: Bundle) = Unit
}
