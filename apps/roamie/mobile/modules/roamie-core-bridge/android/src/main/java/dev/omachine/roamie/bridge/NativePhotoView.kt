// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import android.graphics.Bitmap
import android.graphics.drawable.BitmapDrawable
import android.widget.ImageView
import expo.modules.kotlin.AppContext
import expo.modules.kotlin.viewevent.EventDispatcher
import expo.modules.kotlin.views.ExpoView
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

// Display continuity never grants a read. Drafts belong to one generation.
// Only the open viewer receives a credential-specific pairing for verified blobs.
internal fun canKeepDisplayedPhoto(previous: Map<String, String>?, source: Map<String, String>?): Boolean {
    val pairing = source?.get("displayPairing")
    if (previous == null || source == null || previous["id"] != source["id"] ||
        previous["kind"] != source["kind"] || previous["rendition"] != source["rendition"] ||
        previous["displayPairing"] != pairing
    ) return false
    val samePairing = !pairing.isNullOrEmpty() && source["kind"] == "blob"
    return when (source["rendition"]) {
        "thumbnail" -> samePairing || previous["generation"] == source["generation"]
        "viewer" -> samePairing
        else -> false
    }
}

/** Only dimensions and a request ID leave this view. Attaching again rechecks the
 * generation and the current cache instead of retaining a private bitmap. */
class NativePhotoView(context: Context, appContext: AppContext) : ExpoView(context, appContext) {
    override val shouldUseAndroidLayout = true
    private val onPhotoLoad by EventDispatcher()
    private val image = ImageView(context).apply {
        scaleType = ImageView.ScaleType.CENTER_CROP
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }
    private var loading: Job? = null
    private var source: Map<String, String>? = null
    private var read: (suspend () -> Bitmap?)? = null

    init {
        addView(image, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
    }

    internal fun bind(source: Map<String, String>? = null, read: (suspend () -> Bitmap?)? = null) {
        val previous = this.source
        this.source = source
        this.read = read
        image.scaleType = if (source?.get("fit") == "contain") {
            ImageView.ScaleType.FIT_CENTER
        } else {
            ImageView.ScaleType.CENTER_CROP
        }
        val displayed = (image.drawable as? BitmapDrawable)?.bitmap
        if (isAttachedToWindow && displayed != null && canKeepDisplayedPhoto(previous, source)) {
            report(displayed)
            return
        }
        refresh()
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        refresh()
    }

    override fun onDetachedFromWindow() {
        clear()
        super.onDetachedFromWindow()
    }

    private fun clear() {
        loading?.cancel()
        loading = null
        image.setImageDrawable(null)
    }

    private fun report(bitmap: Bitmap?) {
        onPhotoLoad(mapOf(
            "width" to (bitmap?.width ?: 0),
            "height" to (bitmap?.height ?: 0),
            "requestId" to source?.get("requestId").orEmpty(),
        ))
    }

    private fun refresh() {
        clear()
        if (!isAttachedToWindow) return
        val load = read ?: return
        loading = CoroutineScope(Dispatchers.Main.immediate).launch {
            val bitmap = try {
                withContext(Dispatchers.IO) {
                    load()
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                // A missing preview still leaves the explicit file action available.
                null
            }
            // A failure from a retired read must not clear the new binding.
            if (!isActive) return@launch
            image.setImageBitmap(bitmap)
            report(bitmap)
        }
    }
}
