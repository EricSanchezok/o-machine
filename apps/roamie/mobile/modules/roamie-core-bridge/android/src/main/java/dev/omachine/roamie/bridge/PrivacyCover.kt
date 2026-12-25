// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.os.Build
import android.util.TypedValue
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager.LayoutParams
import android.widget.ImageView
import androidx.activity.ComponentActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat

/** Owns the visual privacy cover, accessibility suppression, IME dismissal, and legacy FLAG_SECURE. */
internal class PrivacyCover {
    private var protectedForOverview = false
    private val covers = mutableMapOf<ViewGroup, View>()
    private val coveredContent = mutableMapOf<View, Int>()

    // FLAG_SECURE protects snapshots on older Android without obscuring the live split pane.
    fun protectSnapshot(owner: ComponentActivity, enabled: Boolean) {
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

    fun show(owner: ComponentActivity, roots: Set<View>, onTap: () -> Unit) {
        protectSnapshot(owner, true)
        val window = owner.window
        if (owner.currentFocus?.onCheckIsTextEditor() == true) {
            WindowCompat.getInsetsController(window, window.decorView).hide(WindowInsetsCompat.Type.ime())
        }
        val canvas = if (owner.darkAppearance()) R.color.roamie_canvas_dark else R.color.roamie_canvas_light
        val mark = TypedValue()
        owner.theme.resolveAttribute(R.attr.roamieBrandMark, mark, true)
        for (root in roots) {
            if (root !is ViewGroup || root in covers) continue
            // The overlay blocks touches. Also remove the conversation from the
            // accessibility tree while covered, without changing its layout.
            for (index in 0 until root.childCount) {
                val child = root.getChildAt(index)
                coveredContent[child] = child.importantForAccessibility
                child.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
            }
            val cover = ImageView(owner).apply {
                id = R.id.roamie_task_cover
                scaleType = ImageView.ScaleType.CENTER
                setBackgroundResource(canvas)
                if (mark.resourceId != 0) setImageResource(mark.resourceId)
                contentDescription = owner.localized().getString(R.string.roamie_resume)
                setOnClickListener { onTap() }
            }
            root.addView(cover, LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT)
            covers[root] = cover
        }
    }

    fun clear() {
        for ((root, cover) in covers) root.removeView(cover)
        covers.clear()
        for ((view, importance) in coveredContent) {
            if (view.importantForAccessibility == View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS) {
                view.importantForAccessibility = importance
            }
        }
        coveredContent.clear()
    }
}
