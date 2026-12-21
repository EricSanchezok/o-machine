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
import android.media.ExifInterface
import android.net.Uri
import android.os.Build
import android.webkit.MimeTypeMap
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File
import java.util.UUID

private const val MAX_DISPLAY_EDGE = 2048
private const val MAX_SOURCE_EDGE = 65536
private const val MAX_SOURCE_PIXELS = 160_000_000L

/** A verified native temporary file. Choose the export type from the decoder,
 * never from the name supplied by another user or a document provider. */
internal data class PreviewFile(val file: File, val mime: String) {
    fun verifyImage(): PreviewFile {
        if (!mime.startsWith("image/")) throw HostFailure("invalid_attachment")
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeFile(file.path, bounds)
        val actual = mediaType(bounds.outMimeType)
        if (!actual.startsWith("image/") || bounds.outWidth !in 1..MAX_SOURCE_EDGE ||
            bounds.outHeight !in 1..MAX_SOURCE_EDGE ||
            bounds.outWidth.toLong() * bounds.outHeight > MAX_SOURCE_PIXELS) {
            throw HostFailure("invalid_attachment")
        }
        val extension = MimeTypeMap.getSingleton().getExtensionFromMimeType(actual)
            ?: throw HostFailure("invalid_attachment")
        if (file.extension.equals(extension, ignoreCase = true)) return PreviewFile(file, actual)
        val corrected = File(file.parentFile, "${UUID.randomUUID()}.$extension")
        if (!file.renameTo(corrected)) throw HostFailure("unavailable")
        return PreviewFile(corrected, actual)
    }

    fun decode(): Bitmap {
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
        while (maxOf(options.outWidth, options.outHeight) / options.inSampleSize > MAX_DISPLAY_EDGE) {
            options.inSampleSize *= 2
        }
        val image = BitmapFactory.decodeFile(file.path, options) ?: throw HostFailure("invalid_attachment")
        if (mime != "image/jpeg") return image
        val exif = ExifInterface(file.path)
        val matrix = Matrix()
        when (exif.getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL)) {
            ExifInterface.ORIENTATION_FLIP_HORIZONTAL -> matrix.setScale(-1f, 1f)
            ExifInterface.ORIENTATION_FLIP_VERTICAL -> matrix.setScale(1f, -1f)
            ExifInterface.ORIENTATION_ROTATE_90 -> matrix.setRotate(90f)
            ExifInterface.ORIENTATION_ROTATE_180 -> matrix.setRotate(180f)
            ExifInterface.ORIENTATION_ROTATE_270 -> matrix.setRotate(270f)
            ExifInterface.ORIENTATION_TRANSPOSE -> { matrix.setScale(1f, -1f); matrix.postRotate(90f) }
            ExifInterface.ORIENTATION_TRANSVERSE -> { matrix.setScale(-1f, 1f); matrix.postRotate(90f) }
            else -> return image
        }
        return Bitmap.createBitmap(image, 0, 0, image.width, image.height, matrix, true)
    }

    suspend fun copy(context: Context, uri: Uri) = withContext(Dispatchers.Main) {
        val clipboard = context.getSystemService(ClipboardManager::class.java)
            ?: throw HostFailure("unavailable")
        clipboard.setPrimaryClip(ClipData.newUri(context.contentResolver, "Roamie", uri))
    }

    fun save(context: Context, destination: Uri) {
        requireDocumentGrant(context, destination, Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        val output = context.contentResolver.openOutputStream(destination, "wt")
            ?: throw HostFailure("unavailable")
        output.use { stream -> file.inputStream().use { it.copyTo(stream) } }
    }
}
