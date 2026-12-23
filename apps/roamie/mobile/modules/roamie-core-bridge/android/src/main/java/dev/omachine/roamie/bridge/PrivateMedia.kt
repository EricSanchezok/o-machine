// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.OpenableColumns
import androidx.core.content.FileProvider
import uniffi.o_machine_roamie_ffi.*
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.io.File
import java.io.InputStream
import java.math.BigInteger
import java.security.SecureRandom
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

private const val MAX_PARTS = 8

class RoamieFileProvider : FileProvider()

internal fun localId(): String = BigInteger(127, SecureRandom()).add(BigInteger.ONE).toString()

/** Provider names are untrusted labels. Only random IDs ever address local files. */
internal class PrivateMedia(private val context: Context) {
    private val directory = File(context.cacheDir, "roamie-attachments").apply { mkdirs() }
    private val preview = File(context.cacheDir, "roamie-previews").apply { mkdirs() }
    private val thumbnailRead = Mutex()
    private val entries = ConcurrentHashMap<String, Entry>()
    private val inFlight = ConcurrentHashMap.newKeySet<File>()

    private data class Entry(
        val file: File,
        val bytes: Long,
        val mime: String,
        val name: String,
        val photo: Boolean,
    ) {
        fun read(): ByteArray {
            if (file.length() != bytes) throw HostFailure("invalid_attachment")
            return file.readBytes().also {
                if (it.size.toLong() != bytes) throw HostFailure("invalid_attachment")
            }
        }
    }

    init {
        val cutoff = System.currentTimeMillis() - 24 * 60 * 60 * 1000L
        for (dir in listOf(directory, preview)) dir.listFiles()?.filter { it.lastModified() < cutoff }?.forEach { it.delete() }
    }

    private fun protect(file: File): File = canonicalFile(file).also { inFlight.add(it) }
    private fun unprotect(file: File) { inFlight.remove(canonicalFile(file)) }

    suspend fun <T> withCameraPhoto(action: suspend (File) -> T): T {
        val capture = File.createTempFile("camera-", ".jpg", preview)
        protect(capture)
        return try {
            action(capture)
        } finally {
            capture.delete()
            unprotect(capture)
        }
    }

    fun uri(file: File, label: String? = null): Uri =
        if (label == null) FileProvider.getUriForFile(context, context.packageName + ".media", file)
        else FileProvider.getUriForFile(context, context.packageName + ".media", file, label)

    private fun importAndRegister(
        input: InputStream,
        remaining: Long,
        mime: String,
        name: String,
        photo: Boolean,
    ): Pair<Map<String, Any>, Long> {
        val file = File.createTempFile("picked-", ".bin", directory)
        protect(file)
        try {
            val length = copyAttachment(input, file, remaining)
            val entry = Entry(file, length, mime, name, photo && isOptimizablePhoto(mime))
            return register(entry) to length
        } catch (failure: Exception) {
            file.delete()
            throw failure
        } finally {
            unprotect(file)
        }
    }

    private fun register(entry: Entry): Map<String, Any> {
        val id = localId()
        entries[id] = entry
        return mapOf("id" to id, "name" to entry.name, "mime" to entry.mime, "bytes" to entry.bytes,
            "photo" to entry.photo)
    }

    fun importCamera(capture: File): Map<String, Any> =
        capture.inputStream().use { importAndRegister(it, MAX_IMPORT_BYTES, "image/jpeg", "photo.jpg", true).first }

    fun importDocuments(sources: List<Uri>, allowPhotoOptimization: Boolean): List<Map<String, Any>> {
        if (sources.size > MAX_PARTS) throw HostFailure("media_too_large")
        val resolver = context.contentResolver
        val imported = mutableListOf<Map<String, Any>>()
        var remaining = MAX_IMPORT_BYTES
        try {
            for (source in sources) {
                requireDocumentGrant(context, source)
                val mime = mediaType(resolver.getType(source))
                val name = resolver.query(source, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                    if (it.moveToFirst()) it.getString(0) else null
                }
                val input = resolver.openInputStream(source) ?: throw HostFailure("invalid_attachment")
                val (display, bytes) = input.use {
                    importAndRegister(
                        it,
                        remaining,
                        mime,
                        mediaDisplayName(name),
                        allowPhotoOptimization && isOptimizablePhoto(mime),
                    )
                }
                imported.add(display)
                remaining -= bytes
            }
            return imported
        } catch (failure: Exception) {
            imported.forEach { release(it.getValue("id").toString()) }
            throw failure
        }
    }

    fun release(id: String) { entries.remove(id)?.file?.delete() }

    fun sweepTemporary() {
        val referenced = entries.values.mapTo(HashSet()) { canonicalFile(it.file) }
        sweepTemporaryFiles(preview, directory, referenced, inFlight.toHashSet())
    }

    // Read one selected file at a time. Originals never cross into JavaScript.
    suspend fun thumbnail(id: String): ByteArray? = thumbnailRead.withLock {
        val entry = entries[id] ?: return@withLock null
        if (!entry.mime.startsWith("image/") || entry.bytes !in 1..8L * 1024 * 1024) {
            return@withLock null
        }
        photoThumbnail(entry.read())
    }

    suspend fun stage(ids: List<String>, revision: String, original: Boolean = false): List<StagedAttachment> {
        if (ids.size > MAX_PARTS || ids.distinct().size != ids.size) throw HostFailure("invalid_attachment")
        val sources = ids.map { entries[it] ?: throw HostFailure("invalid_attachment") }
        if (sources.sumOf { it.bytes } > MAX_IMPORT_BYTES) throw HostFailure("media_too_large")
        return ids.zip(sources).map { (id, entry) ->
            val staged = StagedAttachment(revision, id, entry.mime, entry.name, entry.read())
            if (entry.photo && !original) preparePhoto(staged) else staged
        }
    }

    // Shares are one-shot and never open, overwrite or clear a recipient's editor.
    suspend fun sendShare(session: SessionHandle, share: SharedContent, bot: String?, original: Boolean) {
        val media = stage(share.fileIds, share.id, original)
        if (bot == null) {
            val draft = MessageDraft(share.text, media.map { MessageAttachment.Staged(it.attachmentId) })
            session.enqueue(SendMessageInput(Priority.NORMAL, share.id, draft, null), media)
            return
        }
        val parts = upload(session, media).map { MessageAttachment.Uploaded(it) }
        session.sendBotShare(bot, share.id, MessageDraft(share.text, parts))
    }

    suspend fun upload(session: SessionHandle, files: List<StagedAttachment>): List<UploadedBlob> = files.map { part ->
        val input = part.content.inputStream()
        val reader = object : MediaReader {
            override fun read(maxBytes: UInt): ByteArray {
                val size = minOf(input.available(), maxBytes.toInt())
                return ByteArray(size).also { if (size > 0) input.read(it) }
            }
        }
        withMediaCancellation { cancellation ->
            session.uploadBotAttachment(part.mime, part.name, part.content.size.toULong(), reader, cancellation)
        }
    }

    suspend fun preview(
        session: SessionHandle, kind: String, id: String, mime: String, name: String,
    ): PreviewFile {
        val local = if (kind == "local") entries[id] ?: throw HostFailure("invalid_attachment") else null
        val type = local?.mime ?: mediaType(mime)
        val suffix = previewSuffix(local?.name ?: name, type)
        val target = File(preview, UUID.randomUUID().toString() + "." + suffix)
        protect(target)
        try {
            when {
                local != null -> {
                    if (local.file.length() != local.bytes) throw HostFailure("invalid_attachment")
                    local.file.copyTo(target)
                }
                kind == "blob" -> withMediaCancellation { token ->
                    PreviewWriter(target).use { writer ->
                        session.streamViewerOriginal(id, writer, token)
                        writer.finish()
                    }
                }
                else -> throw HostFailure("invalid_attachment")
            }
            return PreviewFile(target, type)
        } catch (failure: Exception) {
            target.delete()
            unprotect(target)
            throw failure
        }
    }

    suspend fun photo(session: SessionHandle, kind: String, id: String, mime: String, name: String): PreviewFile {
        val source = preview(session, kind, id, mime, name)
        return try {
            val verified = source.verifyImage()
            if (canonicalFile(verified.file) != canonicalFile(source.file)) {
                protect(verified.file)
                unprotect(source.file)
            }
            verified
        } catch (failure: Exception) {
            source.file.delete()
            unprotect(source.file)
            throw failure
        }
    }

    suspend fun <T> withPhoto(
        session: SessionHandle, kind: String, id: String, mime: String, name: String,
        action: (PreviewFile) -> T,
    ): T {
        val image = photo(session, kind, id, mime, name)
        return try {
            action(image)
        } finally {
            releasePreview(image.file, delete = true)
        }
    }

    fun releasePreview(file: File, delete: Boolean) {
        try {
            if (delete) file.delete()
        } finally {
            unprotect(file)
        }
    }

    suspend fun open(session: SessionHandle, kind: String, id: String, mime: String, name: String) {
        val (target, type) = preview(session, kind, id, mime, name)
        try {
            val intent = Intent(Intent.ACTION_VIEW).setDataAndType(uri(target), type)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
            context.startActivity(intent)
            releasePreview(target, delete = false)
        } catch (failure: Exception) {
            releasePreview(target, delete = true)
            throw failure
        }
    }
}
