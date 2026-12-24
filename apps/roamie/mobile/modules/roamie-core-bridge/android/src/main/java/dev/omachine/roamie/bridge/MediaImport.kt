// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Process
import uniffi.o_machine_roamie_ffi.ImageFileType
import uniffi.o_machine_roamie_ffi.detectImageType
import java.io.DataInputStream
import java.io.File
import java.io.InputStream

internal const val MAX_IMPORT_BYTES = 50L * 1024 * 1024
internal const val MAX_LOCAL_PHOTO_BYTES = 20L * 1024 * 1024

private val mimePattern = Regex("[a-z0-9.+_-]+/[a-z0-9.+_-]+")
private val directionalControls = Regex("[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]")
private val optimizablePhotoMimes = setOf("image/jpeg", "image/png", "image/webp")

internal fun isOptimizablePhoto(mime: String): Boolean = mime in optimizablePhotoMimes

/** A hint from a completed private copy, never a substitute for decoding. */
internal fun File.imageTypeHint(): ImageFileType? {
    val prefix = ByteArray(minOf(length(), 32L).toInt())
    DataInputStream(inputStream()).use { it.readFully(prefix) }
    return detectImageType(prefix)
}

internal fun canonicalFile(file: File): File =
    runCatching { file.canonicalFile }.getOrElse { file.absoluteFile }

/** Sweep plaintext preview files and orphaned attachment files while sparing active references. */
internal fun sweepTemporaryFiles(
    previewDir: File,
    attachmentDir: File,
    referenced: Set<File>,
    inFlight: Set<File>,
) {
    for (file in previewDir.listFiles().orEmpty()) {
        if (canonicalFile(file) !in inFlight) file.delete()
    }
    for (file in attachmentDir.listFiles().orEmpty()) {
        val key = canonicalFile(file)
        if (key !in referenced && key !in inFlight) file.delete()
    }
}

internal fun mediaType(value: String?): String =
    value?.substringBefore(';')?.trim()?.takeIf { it.length <= 128 }?.lowercase()
        ?.takeIf(mimePattern::matches) ?: "application/octet-stream"

internal fun mediaDisplayName(value: String?): String {
    val label = value?.substringAfterLast('/')?.substringAfterLast('\\')
        ?.filterNot(Char::isISOControl)?.replace(directionalControls, "")?.trim().orEmpty()
    if (label.isBlank() || label == "." || label == "..") return "file"
    return label.take(180).dropLastWhile(Char::isHighSurrogate)
}

/** Leave room for the verified suffix and for a picker to add a collision number. */
internal fun exportLabel(name: String, suffix: String): String {
    val stem = mediaDisplayName(name).substringBeforeLast('.')
    var end = stem.length
    while (end > 0 && stem.substring(0, end).toByteArray().size > 200) {
        end = stem.offsetByCodePoints(end, -1)
    }
    val label = stem.take(end).trimEnd().takeUnless { it.isBlank() || it.startsWith('.') } ?: "Roamie"
    return "$label.$suffix"
}

/** An incoming intent cannot borrow Roamie's authority over its own providers.
 * Normalize Android's optional user prefix before checking the provider owner.
 */
@Suppress("DEPRECATION")
internal fun requireDocumentGrant(
    context: Context,
    source: Uri,
    access: Int = Intent.FLAG_GRANT_READ_URI_PERMISSION,
) {
    if (source.scheme != "content") throw HostFailure("invalid_attachment")
    val authority = source.authority?.substringAfterLast('@')?.takeIf { it.isNotBlank() }
        ?: throw HostFailure("invalid_attachment")
    val owner = context.packageManager.resolveContentProvider(authority, 0)
        ?: throw HostFailure("invalid_attachment")
    val uid = Process.myUid()
    if (owner.applicationInfo.uid == uid || owner.packageName == context.packageName) {
        throw HostFailure("invalid_attachment")
    }
    val permission = context.checkUriPermission(
        source, Process.myPid(), uid, access,
    )
    if (permission != PackageManager.PERMISSION_GRANTED) throw HostFailure("permission_required")
}

/** Import through a bounded copy. Even a camera holding the original descriptor
 * cannot change the selected file after it has been confirmed. */
internal fun copyAttachment(input: InputStream, target: File, remaining: Long): Long {
    var bytes = 0L
    target.outputStream().use { output ->
        val buffer = ByteArray(64 * 1024)
        while (true) {
            val count = input.read(buffer)
            if (count < 0) break
            if (count == 0) throw HostFailure("invalid_attachment")
            bytes += count
            if (bytes > remaining) throw HostFailure("media_too_large")
            output.write(buffer, 0, count)
        }
    }
    if (bytes == 0L) throw HostFailure("invalid_attachment")
    return bytes
}
