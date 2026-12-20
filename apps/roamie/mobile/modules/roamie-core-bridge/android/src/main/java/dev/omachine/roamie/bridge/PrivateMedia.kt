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
import java.io.File
import java.math.BigInteger
import java.security.SecureRandom
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

private const val MAX_IMPORT_BYTES = 50L * 1024 * 1024
private const val MAX_PARTS = 8

class RoamieFileProvider : FileProvider()

internal fun localId(): String = BigInteger(127, SecureRandom()).add(BigInteger.ONE).toString()

/** Provider names are untrusted labels. Only random IDs ever address local files. */
internal class PrivateMedia(private val context: Context) {
    private val directory = File(context.cacheDir, "roamie-attachments").apply { mkdirs() }
    private val preview = File(context.cacheDir, "roamie-previews").apply { mkdirs() }
    private val entries = ConcurrentHashMap<String, Entry>()

    private data class Entry(val file: File, val mime: String, val name: String, val photo: Boolean)

    init {
        val cutoff = System.currentTimeMillis() - 24 * 60 * 60 * 1000L
        for (dir in listOf(directory, preview)) dir.listFiles()?.filter { it.lastModified() < cutoff }?.forEach { it.delete() }
    }

    fun createPhoto() = File.createTempFile("camera-", ".jpg", preview)
    fun uri(file: File): Uri = FileProvider.getUriForFile(context, context.packageName + ".media", file)

    private fun register(entry: Entry): Map<String, Any> {
        val length = entry.file.length()
        if (length !in 1..MAX_IMPORT_BYTES) throw HostFailure("media_too_large")
        val id = localId()
        entries[id] = entry
        return mapOf("id" to id, "name" to entry.name, "mime" to entry.mime, "bytes" to length)
    }

    fun importCamera(capture: File): Map<String, Any> {
        val file = File(directory, UUID.randomUUID().toString())
        if (!capture.renameTo(file)) throw HostFailure("invalid_attachment")
        return try { register(Entry(file, "image/jpeg", "photo.jpg", true)) }
            catch (failure: Exception) { file.delete(); throw failure }
    }

    fun importDocuments(sources: List<Uri>, photo: Boolean): List<Map<String, Any>> {
        if (sources.size > MAX_PARTS) throw HostFailure("media_too_large")
        val imported = mutableListOf<Map<String, Any>>()
        var remaining = MAX_IMPORT_BYTES
        try {
            for (source in sources) {
                if (source.scheme != "content" || source.authority == context.packageName + ".media")
                    throw HostFailure("invalid_attachment")
                val resolver = context.contentResolver
                val mime = resolver.getType(source)?.takeIf { it.length <= 128 } ?: "application/octet-stream"
                val name = resolver.query(source, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                    if (it.moveToFirst()) it.getString(0) else null
                }?.substringAfterLast('/')?.substringAfterLast('\\')?.filterNot(Char::isISOControl)
                    ?.take(180)?.takeIf { it.isNotBlank() } ?: "file"
                val file = File.createTempFile("picked-", ".bin", directory)
                try {
                    val input = resolver.openInputStream(source) ?: throw HostFailure("invalid_attachment")
                    input.use { stream ->
                        file.outputStream().use { output ->
                            val buffer = ByteArray(64 * 1024)
                            while (true) {
                                val count = stream.read(buffer)
                                if (count <= 0) break
                                remaining -= count
                                if (remaining < 0) throw HostFailure("media_too_large")
                                output.write(buffer, 0, count)
                            }
                        }
                    }
                    imported.add(register(Entry(file, mime, name, photo && mime in setOf("image/jpeg", "image/png"))))
                } catch (failure: Exception) { file.delete(); throw failure }
            }
            return imported
        } catch (failure: Exception) {
            imported.forEach { release(it.getValue("id").toString()) }
            throw failure
        }
    }

    fun release(id: String) { entries.remove(id)?.file?.delete() }

    suspend fun stage(ids: List<String>, revision: String, original: Boolean): List<StagedAttachment> {
        if (ids.size > MAX_PARTS || ids.distinct().size != ids.size) throw HostFailure("invalid_attachment")
        val sources = ids.map { entries[it] ?: throw HostFailure("invalid_attachment") }
        if (sources.sumOf { it.file.length() } > MAX_IMPORT_BYTES) throw HostFailure("media_too_large")
        return ids.zip(sources).map { (id, entry) ->
            val staged = StagedAttachment(revision, id, entry.mime, entry.name, entry.file.readBytes())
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
        session.openBot(bot).use { thread ->
            try {
                val parts = upload(thread, media).map { MessageAttachment.Uploaded(it) }
                thread.prepareInstruction(MessageDraft(share.text, parts), Priority.NORMAL).use { instruction ->
                    thread.sendInstruction(instruction)
                }
            } finally { thread.leave() }
        }
    }

    suspend fun upload(thread: BotThread, files: List<StagedAttachment>): List<UploadedBlob> = files.map { part ->
        val input = part.content.inputStream()
        val reader = object : MediaReader {
            override fun read(maxBytes: UInt): ByteArray {
                val size = minOf(input.available(), maxBytes.toInt())
                return ByteArray(size).also { if (size > 0) input.read(it) }
            }
        }
        MediaCancellation().use { cancellation ->
            thread.uploadAttachment(part.mime, part.name, part.content.size.toULong(), reader, cancellation)
        }
    }

    suspend fun open(session: SessionHandle, kind: String, id: String, mime: String, name: String) {
        if (mime == "application/vnd.android.package-archive") throw HostFailure("invalid_attachment")
        val target = File(preview, UUID.randomUUID().toString() + "." +
            name.substringAfterLast('.', "bin").filter(Char::isLetterOrDigit).take(10))
        when (kind) {
            "local" -> (entries[id]?.file ?: throw HostFailure("invalid_attachment")).copyTo(target)
            "blob" -> MediaCancellation().use { token -> target.writeBytes(session.media(id, token)) }
            else -> throw HostFailure("invalid_attachment")
        }
        val intent = Intent(Intent.ACTION_VIEW).setDataAndType(uri(target), mime)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        try { context.startActivity(intent) }
        catch (failure: Exception) { target.delete(); throw failure }
    }
}
