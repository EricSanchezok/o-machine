// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context

/** Keep system inputs on the native side until the visible confirmation claims its own id. */
internal sealed class SystemEntry(private val kind: String) {
    val id = localId()
    open fun preview(): Map<String, Any> = mapOf("kind" to kind, "id" to id)
}

internal class PairingEntry(val ticket: String) : SystemEntry("pair")
internal class UnavailableEntry : SystemEntry("unavailable")

internal sealed class ConversationEntry(kind: String) : SystemEntry(kind) {
    class Notification(val hint: String) : ConversationEntry("notification")
    class Progress(val reference: String) : ConversationEntry("progress")
}

internal class SharedContent(val text: String, val files: List<Map<String, Any>>) : SystemEntry("share") {
    val fileIds get() = files.map { it.getValue("id") as String }
    override fun preview() = super.preview() + mapOf("text" to text, "files" to files)
}

internal object Incoming {
    private val queue = ArrayDeque<SystemEntry>()
    private var current: SystemEntry? = null
    @Volatile private var signal: (() -> Unit)? = null
    private var media: PrivateMedia? = null

    @Synchronized
    fun files(context: Context): PrivateMedia {
        return media ?: PrivateMedia(context.applicationContext).also { media = it }
    }

    private inline fun <reified T : SystemEntry> claim(id: String?): T = synchronized(this) {
        val item = current
        if (item !is T || item.id != id) throw HostFailure(HostFailureCode.STALE_OPERATION)
        current = null
        item
    }

    fun claimTicket(id: String?): String = claim<PairingEntry>(id).ticket
    fun claimShare(id: String): SharedContent = claim<SharedContent>(id)
    fun claimConversation(id: String): ConversationEntry = claim<ConversationEntry>(id)

    // A system tap can arrive before the launcher restores the conversation.
    // Watch only while visible. Replay the signal after resume, never the claim.
    fun observe(consumer: (() -> Unit)?) {
        val pending = synchronized(this) {
            signal = consumer
            current != null || queue.isNotEmpty()
        }
        if (pending) consumer?.invoke()
    }

    fun post(entry: SystemEntry) {
        synchronized(this) {
            if (queue.size >= 4) {
                if (entry is SharedContent) entry.fileIds.forEach { media?.release(it) }
                return
            }
            queue.addLast(entry)
        }
        signal?.invoke()
    }

    @Synchronized
    fun next(): Map<String, Any>? {
        if (signal == null) return null
        val entry = current ?: queue.removeFirstOrNull() ?: return null
        if (entry !is UnavailableEntry) current = entry
        return entry.preview()
    }
}
