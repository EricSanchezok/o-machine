// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.KeyguardManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.Build
import android.os.PowerManager
import android.view.View
import android.view.ViewTreeObserver
import android.view.WindowManager.LayoutParams
import android.view.inspector.WindowInspector
import androidx.activity.ComponentActivity
import androidx.core.app.MultiWindowModeChangedInfo
import androidx.core.content.ContextCompat
import androidx.core.util.Consumer
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.o_machine_roamie_ffi.ApplicationState

/** Android keeps a started Activity visible behind system panels and in the inactive split pane. */
internal enum class WindowAccess {
    HIDDEN, VISIBLE, INTERACTIVE;

    companion object {
        fun isLauncherExit(reason: String?): Boolean = reason == "recentapps" || reason == "homekey"

        fun resolve(
            started: Boolean,
            unlocked: Boolean,
            resumed: Boolean,
            focused: Boolean,
            covered: Boolean = false,
        ) = when {
            !started || !unlocked || covered -> HIDDEN
            resumed && focused -> INTERACTIVE
            else -> VISIBLE
        }
    }
}

internal class WindowPresence(private val changed: (ApplicationState) -> Unit) : DefaultLifecycleObserver {
    private var activity: ComponentActivity? = null
    private var started = false
    private var resumed = false
    private var coveredByLauncher = false
    private var leavingFullScreen = false
    private var permissionInFlight = false
    private var hiddenCount = 0L
    private val access = MutableStateFlow(WindowAccess.HIDDEN)
    private val observed = mutableSetOf<View>()
    private val privacyCover = PrivacyCover()
    private val refresh = Runnable { activity?.let(::update) }
    // Overview can pause and resume a still-focused Activity. Its final launcher
    // broadcast may be queued behind onResume. Check the returning window at the
    // next frame, before exposing any content, and never resume from a timer.
    private val restoreFocusedWindow = Runnable {
        val owner = activity ?: return@Runnable
        if (coveredByLauncher && started && resumed && !leavingFullScreen && owner.hasWindowFocus()) {
            coveredByLauncher = false
            update(owner)
        }
    }
    private val focusListener = ViewTreeObserver.OnWindowFocusChangeListener { gained ->
        if (gained) coveredByLauncher = false
        // Focus may move between our own windows within one frame.
        activity?.window?.decorView?.apply {
            removeCallbacks(refresh)
            postOnAnimation(refresh)
        }
    }
    // Home starts an exit animation. Release the notification lease and microphone
    // immediately, before onStop. A neighbouring window may leave us visible.
    private val userLeaveListener = Runnable {
        // Showing Android's permission Activity can also trigger this hint. Home,
        // Overview, lock and onStop continue to invalidate an outstanding prompt.
        if (started && !permissionInFlight && activity?.isInMultiWindowMode == false) {
            leavingFullScreen = true
            hide()
        }
    }
    private val multiWindowListener = Consumer<MultiWindowModeChangedInfo> {
        if (it.isInMultiWindowMode) leavingFullScreen = false
        coveredByLauncher = false
        refresh.run()
    }

    // AOSP can keep a live pane in Overview and delay onStop while leaving a split
    // pair for Home. Only use the optional launcher signal to hide, never to reveal.
    // https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/services/core/java/com/android/server/policy/PhoneWindowManager.java
    @Suppress("DEPRECATION")
    private val systemBroadcastReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (intent.action) {
                Intent.ACTION_SCREEN_OFF -> hide()
                Intent.ACTION_CLOSE_SYSTEM_DIALOGS -> onLauncherExit(intent.getStringExtra("reason"))
                else -> refresh.run()
            }
        }
    }

    internal fun onLauncherExit(reason: String?) {
        if (started && WindowAccess.isLauncherExit(reason)) {
            coveredByLauncher = true
            hide()
        }
    }

    fun attach(next: ComponentActivity) {
        if (activity === next) return
        detach()
        activity = next
        if (Build.VERSION.SDK_INT >= 33) next.setRecentsScreenshotEnabled(false)
        next.addOnMultiWindowModeChangedListener(multiWindowListener)
        next.addOnUserLeaveHintListener(userLeaveListener)
        @Suppress("DEPRECATION")
        val filter = IntentFilter(Intent.ACTION_SCREEN_OFF).apply {
            addAction(Intent.ACTION_CLOSE_SYSTEM_DIALOGS)
            addAction(Intent.ACTION_SCREEN_ON)
            addAction(Intent.ACTION_USER_PRESENT)
        }
        ContextCompat.registerReceiver(next, systemBroadcastReceiver, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        next.lifecycle.addObserver(this)
    }

    fun detach() {
        val previous = activity ?: return
        previous.lifecycle.removeObserver(this)
        previous.removeOnMultiWindowModeChangedListener(multiWindowListener)
        previous.removeOnUserLeaveHintListener(userLeaveListener)
        leavingFullScreen = false
        coveredByLauncher = false
        previous.unregisterReceiver(systemBroadcastReceiver)
        started = false
        resumed = false
        previous.window.decorView.removeCallbacks(refresh)
        previous.window.decorView.removeCallbacks(restoreFocusedWindow)
        for (root in observed) root.viewTreeObserver.removeOnWindowFocusChangeListener(focusListener)
        observed.clear()
        privacyCover.clear()
        privacyCover.protectSnapshot(previous, false)
        activity = null
        transition(WindowAccess.HIDDEN)
    }

    override fun onStart(owner: LifecycleOwner) {
        coveredByLauncher = false
        started = true
        refresh.run()
    }

    override fun onResume(owner: LifecycleOwner) {
        leavingFullScreen = false
        resumed = true
        // Schedule unconditionally: a queued ACTION_CLOSE_SYSTEM_DIALOGS broadcast
        // can arrive after onResume and set coveredByLauncher before the next frame.
        activity?.window?.decorView?.apply {
            removeCallbacks(restoreFocusedWindow)
            postOnAnimation(restoreFocusedWindow)
        }
        refresh.run()
    }

    override fun onPause(owner: LifecycleOwner) {
        resumed = false
        activity?.window?.decorView?.removeCallbacks(restoreFocusedWindow)
        refresh.run()
    }

    override fun onStop(owner: LifecycleOwner) {
        started = false
        hide()
    }

    override fun onDestroy(owner: LifecycleOwner) = detach()

    private fun refreshObservedWindows(owner: ComponentActivity): Set<View> {
        val main = owner.window.decorView
        val current = mutableSetOf(main)
        if (Build.VERSION.SDK_INT >= 29) {
            val token = (main.layoutParams as? LayoutParams)?.token
            WindowInspector.getGlobalWindowViews().filterTo(current) { root ->
                token != null && (root.layoutParams as? LayoutParams)?.token == token
            }
        }
        for (root in observed - current) root.viewTreeObserver.removeOnWindowFocusChangeListener(focusListener)
        for (root in current - observed) root.viewTreeObserver.addOnWindowFocusChangeListener(focusListener)
        observed.clear()
        observed.addAll(current)
        return current
    }

    private fun update(owner: ComponentActivity) {
        val current = refreshObservedWindows(owner)
        val unlocked = owner.getSystemService(PowerManager::class.java).isInteractive &&
            !owner.getSystemService(KeyguardManager::class.java).isKeyguardLocked
        val next = WindowAccess.resolve(
            started, unlocked, resumed, current.any { it.hasWindowFocus() },
            covered = coveredByLauncher || leavingFullScreen,
        )
        if (next == WindowAccess.HIDDEN) return hide()
        privacyCover.protectSnapshot(owner, next != WindowAccess.INTERACTIVE)
        privacyCover.clear()
        transition(next)
    }

    fun interactiveEpoch(): Long? {
        refresh.run()
        return hiddenCount.takeIf { access.value == WindowAccess.INTERACTIVE }
    }

    suspend fun awaitInteractive(): Long? {
        refresh.run()
        val state = access.first { it != WindowAccess.VISIBLE }
        return hiddenCount.takeIf { state == WindowAccess.INTERACTIVE }
    }

    suspend fun awaitInterruption() {
        access.first { it != WindowAccess.INTERACTIVE }
    }

    private fun hide() {
        transition(WindowAccess.HIDDEN)
        val owner = activity ?: return
        val roots = refreshObservedWindows(owner)
        privacyCover.show(owner, roots) { restoreFocusedWindow.run() }
    }

    private fun transition(next: WindowAccess) {
        val previous = access.value
        if (previous == next) return
        access.value = next
        if (next == WindowAccess.HIDDEN) {
            hiddenCount++
            changed(ApplicationState.BACKGROUND)
        } else if (previous == WindowAccess.HIDDEN) {
            changed(ApplicationState.FOREGROUND)
        }
    }

    // Both dismissal of the launch screen and a permission result can precede focus.
    // Never carry a request across Home or lock, even if focus returns immediately.
    private suspend fun awaitFocus(visibilityEpoch: Long, timeoutMs: Long = 2_000) {
        val state = withTimeoutOrNull(timeoutMs) { access.first { it != WindowAccess.VISIBLE } }
        if (state != WindowAccess.INTERACTIVE || hiddenCount != visibilityEpoch) {
            throw HostFailure(HostFailureCode.CANCELLED)
        }
    }

    suspend fun guardPermissionRequest(waitForLaunch: Boolean = false, request: suspend () -> Unit) {
        val visibilityEpoch = hiddenCount
        // A tap in the other pane can reach JS before the next focus callback.
        // Always recheck the real window before admitting the gesture.
        refresh.run()
        if (waitForLaunch) {
            awaitFocus(visibilityEpoch)
        } else if (access.value == WindowAccess.VISIBLE && activity?.isInMultiWindowMode == true) {
            awaitFocus(visibilityEpoch, timeoutMs = 250)
        }
        if (permissionInFlight || access.value != WindowAccess.INTERACTIVE) {
            throw HostFailure(HostFailureCode.CANCELLED)
        }
        permissionInFlight = true
        try {
            request()
            awaitFocus(visibilityEpoch)
        } finally {
            permissionInFlight = false
        }
    }
}
