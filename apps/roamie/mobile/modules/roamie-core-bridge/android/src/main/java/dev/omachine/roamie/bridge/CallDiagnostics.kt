// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

/** One in-memory call. The share sheet can background the app and replace the
 * runtime session. Only the same pairing may see its trace after that transition. */
internal class CallDiagnostics {
    enum class Event {
        START, READY, SPEECH, TRANSCRIBING, NO_TRANSCRIPT, WAITING, REPLY, SYNTHESIZING,
        AUDIO_READY, PLAYING, PAUSED, RESUMED, INTERRUPTED, FINISHED, READING_FAILED,
        ROUTE, OUTPUT, OUTPUT_LOST, MUTED, UNMUTED, SUSPENDED, ENDED, FAILED,
    }

    private data class Entry(val elapsedMs: Long, val event: Event, val category: String?)
    private val startedAt = System.nanoTime()
    private val entries = ArrayDeque<Entry>()
    private var pairingInstance: String? = null

    /** Start timing before the permission prompt. No export until the owner is known. */
    @Synchronized fun bindToPairing(instance: String) {
        check(pairingInstance == null)
        pairingInstance = instance
    }

    @Synchronized fun record(event: Event, category: String? = null) {
        val safeCategory = when (category) {
            null -> null
            "speaker", "earpiece", "wired", "bluetooth", "external", "auto" -> category
            else -> "unknown"
        }
        // Polling the same device should not evict the timeline during a long reply.
        val previous = if (event == Event.ROUTE || event == Event.OUTPUT) {
            entries.lastOrNull { it.event == event || it.event == Event.AUDIO_READY || it.event == Event.UNMUTED }
        } else entries.lastOrNull()
        if (previous?.event == event && previous.category == safeCategory) return
        if (entries.size == 64) entries.removeFirst()
        entries.addLast(Entry((System.nanoTime() - startedAt) / 1_000_000, event, safeCategory))
    }

    @Synchronized fun summary(instance: String): String {
        if (instance != pairingInstance || entries.isEmpty()) return ""
        return entries.joinToString(separator = "\n", prefix = "\nVoice (ms from call start)\n") {
            "${it.elapsedMs} ${it.event.name.lowercase()}" + (it.category?.let { name -> " $name" } ?: "")
        }
    }
}
