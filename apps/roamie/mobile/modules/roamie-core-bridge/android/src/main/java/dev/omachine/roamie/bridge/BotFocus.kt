// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.*
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import uniffi.o_machine_roamie_ffi.*

/** A live cursor and an optional paging cursor belong to one opening. */
internal class BotFocus(private val publish: (Map<String, Any>) -> Unit) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val selection = Mutex()
    private var opening: Opening? = null

    private inner class Opening(
        val generation: String,
        val id: String,
        val token: String,
        val thread: BotThread,
    ) {
        // Selection owns one reference. Commands retain the handle under
        // selection's lock, then perform I/O without holding that lock.
        private val references = AtomicInteger(1)
        private val cursor = thread.subscribe()
        private val paging = Mutex()
        private var live: BotTimeline? = null
        private var history: BotTimeline? = null
        private fun update(state: BotThreadSnapshot?, content: String?): Map<String, Any> = buildMap {
            put("generation", generation)
            put("bot", id)
            put("opening", token)
            put("connection", state?.connection?.name?.lowercase() ?: "disconnected")
            state?.activity?.let {
                put("name", it.name)
                put("status", it.status.name.lowercase())
            }
            if (content != null) put("timeline", content)
        }

        private val observer = scope.launch {
            try {
                var state = cursor.latest()
                while (isActive) {
                    val timeline = state.timeline
                    if (timeline == null || state.connection == ConnectionState.DISCONNECTED) {
                        timeline?.close()
                        publish(update(state, null))
                        releaseHistory()
                    } else {
                        val content = try {
                            val view = timeline.processView()
                            paging.withLock {
                                live?.close()
                                live = timeline
                            }
                            view
                        } catch (error: Exception) {
                            timeline.close()
                            throw error
                        }
                        if (isActive) publish(update(state, content))
                    }
                    if (state.connection == ConnectionState.DISCONNECTED) break
                    state = cursor.changed()
                }
            } catch (_: BridgeException) {
                if (isActive) {
                    publish(update(null, null))
                    releaseHistory()
                }
            }
        }

        private suspend fun releaseHistory() = paging.withLock {
            live?.close()
            live = null
            history?.close()
            history = null
        }

        suspend fun earlier(): String = paging.withLock {
            val page = history ?: live ?: throw HostFailure(HostFailureCode.UNAVAILABLE)
            val next = thread.loadEarlier(page, 50u)
            val view = try { next.processView() }
            catch (error: Exception) { next.close(); throw error }
            history?.close()
            history = next
            view
        }

        suspend fun latest() = paging.withLock {
            history?.close()
            history = null
        }

        fun retain() {
            references.incrementAndGet()
        }

        fun release() {
            if (references.decrementAndGet() == 0) thread.close()
        }

        suspend fun leave() = withContext(NonCancellable) {
            // Leave cancels Rust work immediately. Releasing the Kotlin handle
            // waits for the last command, including a concurrently cancelled one.
            try {
                thread.leave()
                cursor.cancel()
                observer.cancelAndJoin()
                cursor.close()
                releaseHistory()
            } finally {
                release()
            }
        }
    }

    suspend fun command(session: SessionHandle, id: String, action: String, argument: String): String? {
        val generation = session.id().generation
        if (action == "open" || action == "leave") {
            selection.withLock {
                if (!scope.isActive) throw HostFailure(HostFailureCode.CLOSED)
                val previous = opening
                if (action == "leave" && (previous?.id != id || previous.generation != generation ||
                    previous.token != argument)) return null
                opening = null
                previous?.leave()
                if (action == "open") opening = Opening(generation, id, argument, session.openBot(id))
            }
            return null
        }
        val current = selection.withLock {
            val selected = opening ?: throw HostFailure(HostFailureCode.STALE_OPERATION)
            if (selected.generation != generation || selected.id != id ||
                ((action == "earlier" || action == "latest") && selected.token != argument)) {
                throw HostFailure(HostFailureCode.STALE_OPERATION)
            }
            selected.retain()
            selected
        }
        try {
            when (action) {
                "earlier" -> return current.earlier()
                "latest" -> current.latest()
                "stop" -> current.thread.stop()
                "close" -> current.thread.closePermanently()
                "rename" -> current.thread.rename(argument)
                "release" -> current.thread.releaseComposition(argument)
                else -> throw HostFailure(HostFailureCode.UNAVAILABLE)
            }
            return null
        } finally {
            current.release()
        }
    }

    suspend fun clear() = selection.withLock {
        val previous = opening
        opening = null
        previous?.leave()
        Unit
    }

    fun shutdown(): Job =
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
            selection.withLock {
                val previous = opening
                opening = null
                scope.cancel()
                previous?.leave()
            }
        }
}
