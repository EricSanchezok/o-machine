// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import android.view.View
import android.view.inputmethod.InputMethodManager
import com.facebook.react.uimanager.PointerEvents
import com.facebook.react.views.view.ReactViewGroup

/** Keep all layers in the activity, but give only the top one input. */
class OverlaySurface(context: Context) : ReactViewGroup(context) {
    fun setCovered(covered: Boolean) {
        pointerEvents = if (covered) PointerEvents.NONE else PointerEvents.AUTO
        importantForAccessibility = if (covered) IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
            else IMPORTANT_FOR_ACCESSIBILITY_AUTO
        descendantFocusability = if (covered) FOCUS_BLOCK_DESCENDANTS else FOCUS_BEFORE_DESCENDANTS
        if (covered && hasFocus()) clearFocus()
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        // A blurred editor can keep serving the IME until a non-editor takes
        // focus. Otherwise the first Tab can reopen the keyboard over a photo.
        if (!isInTouchMode || hasFocus() || descendantFocusability == FOCUS_BLOCK_DESCENDANTS) return
        if (context.getSystemService(InputMethodManager::class.java)?.isAcceptingText == true) {
            isFocusableInTouchMode = true
            requestFocus()
        }
    }

    override fun addFocusables(views: ArrayList<View>, direction: Int, focusableMode: Int) {
        val start = views.size
        super.addFocusables(views, direction, focusableMode)
        // Composite controls expose one action. A decorative avatar, preview or
        // switch inside the action can still advertise its own Android Tab stop.
        for (index in views.lastIndex downTo start) {
            val candidate = views[index]
            if (candidate === this || !candidate.isImportantForAccessibility) views.removeAt(index)
        }
    }
}
