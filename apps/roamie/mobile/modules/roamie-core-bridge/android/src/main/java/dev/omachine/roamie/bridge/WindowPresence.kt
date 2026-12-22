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
import android.util.TypedValue
import android.view.View
import android.view.ViewGroup
import android.view.ViewTreeObserver
import android.view.WindowManager.LayoutParams
import android.view.inspector.WindowInspector
import android.widget.ImageView
import androidx.activity.ComponentActivity
import androidx.core.app.MultiWindowModeChangedInfo
import androidx.core.content.ContextCompat
import androidx.core.util.Consumer
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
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
        fun resolve(started: Boolean, unlocked: Boolean, resumed: Boolean, focused: Boolean, overview: Boolean = false) = when {
            !started || !unlocked || overview -> HIDDEN
            resumed && focused -> INTERACTIVE
            else -> VISIBLE
        }
    }
}

internal class WindowPresence(private val changed: (ApplicationState) -> Unit) : DefaultLifecycleObserver {
    private var activity: ComponentActivity? = null
    private var started = false
    private var resumed = false
    private var protectedForOverview = false
    private var inOverview = false
    private var hiddenCount = 0L
    private val access = MutableStateFlow(WindowAccess.HIDDEN)
    private val observed = mutableSetOf<View>()
    private val covers = mutableMapOf<ViewGroup, View>()
    private val refresh = Runnable { activity?.let(::update) }
    private val focus = ViewTreeObserver.OnWindowFocusChangeListener { gained ->
        if (gained) inOverview = false
        // Focus may move between our own windows within one frame.
        activity?.window?.decorView?.apply {
            removeCallbacks(refresh)
            postOnAnimation(refresh)
        }
    }
    private val multiWindow = Consumer<MultiWindowModeChangedInfo> {
        inOverview = false
        refresh.run()
    }

    // AOSP can retain a live, resumed Activity in Overview. The screenshot policy alone
    // applies only to snapshots. Treat this optional launcher hint as a reason to hide,
    // never as a reason to reveal content or authorize a gesture.
    // https://android.googlesource.com/platform/frameworks/base/+/refs/heads/main/services/core/java/com/android/server/policy/PhoneWindowManager.java
    @Suppress("DEPRECATION")
    private val screen = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (intent.action) {
                Intent.ACTION_SCREEN_OFF -> hide()
                Intent.ACTION_CLOSE_SYSTEM_DIALOGS -> if (started && intent.getStringExtra("reason") == "recentapps") {
                    inOverview = true
                    hide()
                }
                else -> refresh.run()
            }
        }
    }

    fun attach(next: ComponentActivity) {
        if (activity === next) return
        detach()
        activity = next
        if (Build.VERSION.SDK_INT >= 33) next.setRecentsScreenshotEnabled(false)
        next.addOnMultiWindowModeChangedListener(multiWindow)
        @Suppress("DEPRECATION")
        val filter = IntentFilter(Intent.ACTION_SCREEN_OFF).apply {
            addAction(Intent.ACTION_CLOSE_SYSTEM_DIALOGS)
            addAction(Intent.ACTION_SCREEN_ON)
            addAction(Intent.ACTION_USER_PRESENT)
        }
        ContextCompat.registerReceiver(next, screen, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        next.lifecycle.addObserver(this)
    }

    fun detach() {
        val previous = activity ?: return
        previous.lifecycle.removeObserver(this)
        previous.removeOnMultiWindowModeChangedListener(multiWindow)
        inOverview = false
        previous.unregisterReceiver(screen)
        started = false
        resumed = false
        previous.window.decorView.removeCallbacks(refresh)
        for (root in observed) root.viewTreeObserver.removeOnWindowFocusChangeListener(focus)
        observed.clear()
        uncover()
        protectSnapshot(previous, false)
        activity = null
        transition(WindowAccess.HIDDEN)
    }

    override fun onStart(owner: LifecycleOwner) {
        inOverview = false
        started = true
        refresh.run()
    }

    override fun onResume(owner: LifecycleOwner) {
        resumed = true
        refresh.run()
    }

    override fun onPause(owner: LifecycleOwner) {
        resumed = false
        refresh.run()
    }

    override fun onStop(owner: LifecycleOwner) {
        started = false
        hide()
    }

    override fun onDestroy(owner: LifecycleOwner) = detach()

    private fun update(owner: ComponentActivity) {
        val main = owner.window.decorView
        val current = mutableSetOf(main)
        if (Build.VERSION.SDK_INT >= 29) {
            val token = (main.layoutParams as? LayoutParams)?.token
            WindowInspector.getGlobalWindowViews().filterTo(current) { root ->
                token != null && (root.layoutParams as? LayoutParams)?.token == token
            }
        }
        for (root in observed - current) root.viewTreeObserver.removeOnWindowFocusChangeListener(focus)
        for (root in current - observed) root.viewTreeObserver.addOnWindowFocusChangeListener(focus)
        observed.clear()
        observed.addAll(current)
        val unlocked = owner.getSystemService(PowerManager::class.java).isInteractive &&
            !owner.getSystemService(KeyguardManager::class.java).isKeyguardLocked
        val next = WindowAccess.resolve(started, unlocked, resumed, current.any { it.hasWindowFocus() }, inOverview)
        if (next == WindowAccess.HIDDEN) return hide()
        protectSnapshot(owner, next != WindowAccess.INTERACTIVE)
        uncover()
        transition(next)
    }

    // FLAG_SECURE protects snapshots on older Android without obscuring the live split pane.
    private fun protectSnapshot(owner: ComponentActivity, enabled: Boolean) {
        if (Build.VERSION.SDK_INT >= 33) return
        val window = owner.window
        if (enabled && window.attributes.flags and LayoutParams.FLAG_SECURE == 0) {
            window.addFlags(LayoutParams.FLAG_SECURE)
            protectedForOverview = true
        } else if (!enabled && protectedForOverview) {
            window.clearFlags(LayoutParams.FLAG_SECURE)
            protectedForOverview = false
        }
    }

    private fun uncover() {
        for ((root, cover) in covers) root.removeView(cover)
        covers.clear()
    }

    private fun hide() {
        transition(WindowAccess.HIDDEN)
        val owner = activity ?: return
        protectSnapshot(owner, true)
        val window = owner.window
        if (owner.currentFocus?.onCheckIsTextEditor() == true) {
            WindowCompat.getInsetsController(window, window.decorView).hide(WindowInsetsCompat.Type.ime())
        }
        val canvas = if (owner.darkAppearance()) R.color.roamie_canvas_dark else R.color.roamie_canvas_light
        val mark = TypedValue()
        owner.theme.resolveAttribute(R.attr.roamieBrandMark, mark, true)
        for (root in observed) {
            if (root !is ViewGroup || root in covers) continue
            val cover = ImageView(owner).apply {
                scaleType = ImageView.ScaleType.CENTER
                setBackgroundResource(canvas)
                if (mark.resourceId != 0) setImageResource(mark.resourceId)
                contentDescription = owner.localized().getString(R.string.roamie_resume)
                isClickable = true
            }
            root.addView(cover, LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT)
            covers[root] = cover
        }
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
    private suspend fun awaitFocus(visibilityEpoch: Long) {
        val state = withTimeoutOrNull(2_000) { access.first { it != WindowAccess.VISIBLE } }
        if (state != WindowAccess.INTERACTIVE || hiddenCount != visibilityEpoch) {
            throw HostFailure("operation_cancelled")
        }
    }

    suspend fun guardPermissionRequest(waitForLaunch: Boolean = false, request: suspend () -> Unit) {
        val visibilityEpoch = hiddenCount
        if (waitForLaunch) awaitFocus(visibilityEpoch)
        if (access.value != WindowAccess.INTERACTIVE) throw HostFailure("operation_cancelled")
        request()
        awaitFocus(visibilityEpoch)
    }
}
