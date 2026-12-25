// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.graphics.Matrix
import android.net.Uri
import android.os.Build
import android.webkit.MimeTypeMap
import androidx.exifinterface.media.ExifInterface
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.o_machine_roamie_ffi.ImageFileType
import uniffi.o_machine_roamie_ffi.previewOriginalPhoto
import java.io.File
import java.io.IOException
import java.util.UUID

private const val MAX_DISPLAY_EDGE = 2048
private const val MAX_SOURCE_EDGE = 65536
private const val MAX_SOURCE_PIXELS = 160_000_000L

/** A verified native temporary file. Choose the export type from the decoder,
 * never from the name supplied by another user or a document provider. */
internal class OriginalFile(val file: File, val mime: String, private val preview: ByteArray? = null) {
    suspend fun prepareImage(requireImage: Boolean, rename: (File, File) -> Boolean = File::renameTo): OriginalFile {
        if (!mediaType(mime).startsWith("image/")) throw HostFailure(HostFailureCode.INVALID_ATTACHMENT)
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeFile(file.path, bounds)
        val platform = mediaType(bounds.outMimeType)
        val hint = file.imageTypeHint()
        val native = platform.startsWith("image/") && bounds.outWidth in 1..MAX_SOURCE_EDGE &&
            bounds.outHeight in 1..MAX_SOURCE_EDGE && bounds.outWidth.toLong() * bounds.outHeight <= MAX_SOURCE_PIXELS
        val fallback = if (!native && hint != null) compatibilityPreview() else null
        val type = when {
            native -> hint ?: MimeTypeMap.getSingleton().getExtensionFromMimeType(platform)?.let { ImageFileType(platform, it, false) }
            fallback != null -> hint
            else -> null
        }
        if (requireImage && type == null) throw HostFailure(HostFailureCode.INVALID_ATTACHMENT)
        // Keep unknown data inert, without trusting the incoming suffix.
        val exportMime = type?.mime ?: "application/octet-stream"
        val suffix = type?.suffix ?: "bin"
        val target = if (file.extension.equals(suffix, ignoreCase = true)) file else {
            val corrected = File(file.parentFile, "${UUID.randomUUID()}.$suffix")
            if (!rename(file, corrected)) throw HostFailure(HostFailureCode.UNAVAILABLE)
            corrected
        }
        return OriginalFile(target, exportMime, if (requireImage) fallback else null)
    }

    private suspend fun compatibilityPreview(): ByteArray? {
        if (file.length() !in 1..MAX_LOCAL_PHOTO_BYTES) return null
        return previewOriginalPhoto(file.readBytes())
    }

    suspend fun decode(): Bitmap {
        if (!mime.startsWith("image/")) throw HostFailure(HostFailureCode.INVALID_ATTACHMENT)
        // Some platform codecs can read bounds but fail on the first pixel.
        // Only recover codec failures. Do not swallow cancellation or OOM.
        val bytes = preview ?: try {
            return decodeNative()
        } catch (_: IOException) {
            compatibilityPreview() ?: throw HostFailure(HostFailureCode.INVALID_ATTACHMENT)
        }
        return BitmapFactory.decodeByteArray(bytes, 0, bytes.size) ?: throw HostFailure(HostFailureCode.INVALID_ATTACHMENT)
    }

    private fun decodeNative(): Bitmap {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) return decodeLegacy()
        return ImageDecoder.decodeBitmap(ImageDecoder.createSource(file)) { decoder, info, _ ->
            val width = info.size.width
            val height = info.size.height
            val scale = maxOf(width, height) / MAX_DISPLAY_EDGE.toDouble()
            if (scale > 1) {
                decoder.setTargetSize(maxOf(1, (width / scale).toInt()), maxOf(1, (height / scale).toInt()))
            }
            decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
        }
    }

    private fun decodeLegacy(): Bitmap {
        val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeFile(file.path, options)
        options.inJustDecodeBounds = false
        options.inSampleSize = 1
        while (maxOf(options.outWidth, options.outHeight) > MAX_DISPLAY_EDGE * options.inSampleSize) {
            options.inSampleSize *= 2
        }
        val orientation = if (mime == "image/jpeg") jpegOrientation() else null
        val source = BitmapFactory.decodeFile(file.path, options) ?: throw IOException("Cannot decode photo")
        return if (orientation == null) source else orientPreview(source, orientation)
    }

    private fun jpegOrientation(): Matrix? {
        val exif = try {
            ExifInterface(file.path)
        } catch (_: IOException) {
            // Damaged metadata alone need not prevent a valid pixel decode.
            return null
        }
        // AndroidX defines rotation after a horizontal reflection. Older
        // framework decoders can miss the orientation even on a valid JPEG.
        if (!exif.isFlipped && exif.rotationDegrees == 0) return null
        return Matrix().apply {
            if (exif.isFlipped) setScale(-1f, 1f)
            postRotate(exif.rotationDegrees.toFloat())
        }
    }

    suspend fun copy(context: Context, uri: Uri) = withContext(Dispatchers.Main) {
        val clipboard = context.getSystemService(ClipboardManager::class.java)
            ?: throw HostFailure(HostFailureCode.UNAVAILABLE)
        clipboard.setPrimaryClip(ClipData.newUri(context.contentResolver, "Roamie", uri))
    }

    fun share(context: Context, uri: Uri) {
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = mime
            clipData = ClipData.newUri(context.contentResolver, "Roamie", uri)
            putExtra(Intent.EXTRA_STREAM, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        context.startActivity(Intent.createChooser(intent, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }

    fun save(context: Context, destination: Uri) {
        requireDocumentGrant(context, destination, Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        val output = context.contentResolver.openOutputStream(destination, "wt")
            ?: throw HostFailure(HostFailureCode.UNAVAILABLE)
        output.use { stream -> file.inputStream().use { it.copyTo(stream) } }
    }
}

/** Takes ownership of the decoded source. Only the returned bitmap belongs to the viewer. */
internal fun orientPreview(source: Bitmap, orientation: Matrix): Bitmap {
    var result: Bitmap? = null
    try {
        result = Bitmap.createBitmap(source, 0, 0, source.width, source.height, orientation, true)
        return result
    } finally {
        if (result !== source) source.recycle()
    }
}
