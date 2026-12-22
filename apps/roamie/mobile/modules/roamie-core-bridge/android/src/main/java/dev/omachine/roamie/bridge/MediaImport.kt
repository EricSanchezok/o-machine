// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Process
import java.io.File
import java.io.InputStream

internal const val MAX_IMPORT_BYTES = 50L * 1024 * 1024

private val mimePattern = Regex("[a-z0-9.+_-]+/[a-z0-9.+_-]+")
private val directionalControls = Regex("[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]")
private val optimizablePhotoMimes = setOf("image/jpeg", "image/png", "image/webp")

internal fun isOptimizablePhoto(mime: String): Boolean = mime in optimizablePhotoMimes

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
    value?.takeIf { it.length <= 128 }?.substringBefore(';')?.trim()?.lowercase()
        ?.takeIf(mimePattern::matches) ?: "application/octet-stream"

internal fun mediaDisplayName(value: String?): String {
    val label = value?.substringAfterLast('/')?.substringAfterLast('\\')
        ?.filterNot(Char::isISOControl)?.replace(directionalControls, "")?.trim().orEmpty()
    if (label.isBlank() || label == "." || label == "..") return "file"
    return label.take(180).dropLastWhile(Char::isHighSurrogate)
}

internal fun previewSuffix(name: String, mime: String): String {
    val suffix = mediaDisplayName(name).substringAfterLast('.', "").trim().lowercase()
    if (mime == "application/vnd.android.package-archive" || suffix == "apk") {
        throw HostFailure("invalid_attachment")
    }
    return suffix.takeIf { it.length in 1..10 && it.all(Char::isLetterOrDigit) } ?: "bin"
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
