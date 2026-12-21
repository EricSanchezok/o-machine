// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.os.Build
import android.view.View
import android.view.ViewGroup
import android.view.ViewTreeObserver
import android.view.WindowManager.LayoutParams
import android.view.inspector.WindowInspector
import android.widget.ImageView
import androidx.activity.ComponentActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.o_machine_roamie_ffi.ApplicationState

/** The launcher can keep the conversation resumed and render it live in Overview.
 * An in-app dialog can also take focus. Observe all windows of this activity together.
 */
internal class WindowPresence(private val changed: (ApplicationState) -> Unit) : DefaultLifecycleObserver {
    private var activity: ComponentActivity? = null
    private var resumed = false
    private var protectedForOverview = false
    private var stopCount = 0L
    private val state = MutableStateFlow(ApplicationState.BACKGROUND)
    private val observed = mutableSetOf<View>()
    private val covers = mutableMapOf<ViewGroup, View>()
    private val refreshAfterFocusChange = Runnable {
        if (resumed) activity?.let(::refreshFocus)
    }
    private val focus = ViewTreeObserver.OnWindowFocusChangeListener {
        val root = activity?.window?.decorView ?: return@OnWindowFocusChangeListener
        // Let focus move into a new dialog or the first pointer land on the
        // split-screen cover before revealing the controls underneath.
        root.removeCallbacks(refreshAfterFocusChange)
        root.postOnAnimation(refreshAfterFocusChange)
    }

    fun attach(next: ComponentActivity) {
        if (activity === next) return
        detach()
        activity = next
        if (Build.VERSION.SDK_INT >= 33) next.setRecentsScreenshotEnabled(false)
        next.lifecycle.addObserver(this)
    }

    fun detach() {
        val previous = activity ?: return
        previous.lifecycle.removeObserver(this)
        resumed = false
        previous.window.decorView.removeCallbacks(refreshAfterFocusChange)
        for (root in observed) root.viewTreeObserver.removeOnWindowFocusChangeListener(focus)
        observed.clear()
        uncover(previous)
        activity = null
        stopCount++
        transition(ApplicationState.BACKGROUND)
    }

    override fun onResume(owner: LifecycleOwner) {
        resumed = true
        refreshAfterFocusChange.run()
    }

    override fun onPause(owner: LifecycleOwner) {
        resumed = false
        leaveForeground()
    }

    override fun onStop(owner: LifecycleOwner) {
        stopCount++
        transition(ApplicationState.BACKGROUND)
    }

    override fun onDestroy(owner: LifecycleOwner) = detach()

    private fun refreshFocus(owner: ComponentActivity) {
        val main = owner.window.decorView
        val current = mutableSetOf(main)
        // The activity window supports focus listeners on every supported API.
        // Only discovery of extra windows requires WindowInspector.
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
        if (current.any { it.hasWindowFocus() }) enterForeground() else leaveForeground()
    }

    private fun enterForeground() {
        activity?.let(::uncover)
        transition(ApplicationState.FOREGROUND)
    }

    private fun uncover(owner: ComponentActivity) {
        for ((root, cover) in covers) root.removeView(cover)
        covers.clear()
        if (protectedForOverview) {
            owner.window.clearFlags(LayoutParams.FLAG_SECURE)
            protectedForOverview = false
        }
    }

    private fun leaveForeground() {
        transition(ApplicationState.INACTIVE)
        val owner = activity ?: return
        val window = owner.window
        if (owner.currentFocus?.onCheckIsTextEditor() == true) {
            // The keyboard can display the last word outside our window.
            WindowCompat.getInsetsController(window, window.decorView).hide(WindowInsetsCompat.Type.ime())
        }
        if (Build.VERSION.SDK_INT < 33 && window.attributes.flags and LayoutParams.FLAG_SECURE == 0) {
            window.addFlags(LayoutParams.FLAG_SECURE)
            protectedForOverview = true
        }
        val dark = owner.darkAppearance()
        val surface = if (dark) R.color.roamie_surface_dark else R.color.roamie_surface_light
        val ink = if (dark) R.color.roamie_ink_dark else R.color.roamie_ink_light
        for (root in observed) {
            if (root !is ViewGroup || !root.isShown || root in covers) continue
            val cover = ImageView(owner).apply {
                scaleType = ImageView.ScaleType.CENTER
                setImageResource(R.drawable.roamie_face)
                setColorFilter(owner.getColor(ink))
                setBackgroundResource(surface)
                contentDescription = owner.localized().getString(R.string.roamie_resume)
                setOnClickListener { refreshAfterFocusChange.run() }
            }
            root.addView(cover, LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT)
            covers[root] = cover
        }
    }

    private fun transition(next: ApplicationState) {
        if (state.value == next) return
        state.value = next
        changed(next)
    }

    /** A permission result can precede focus. Never carry the gesture across Home. */
    suspend fun guardPermissionRequest(request: suspend () -> Unit) {
        if (state.value != ApplicationState.FOREGROUND) throw HostFailure("operation_cancelled")
        val stopsBeforeRequest = stopCount
        request()
        val after = withTimeoutOrNull(2_000) { state.first { it != ApplicationState.INACTIVE } }
        if (after != ApplicationState.FOREGROUND || stopsBeforeRequest != stopCount) throw HostFailure("operation_cancelled")
    }
}
