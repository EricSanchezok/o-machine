// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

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
                        val content = try { timeline.processView() }
                        catch (error: Exception) { timeline.close(); throw error }
                        paging.withLock {
                            live?.close()
                            live = timeline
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
            val page = history ?: live ?: throw HostFailure("unavailable")
            val next = thread.loadEarlier(page, 50u)
            history?.close()
            history = next
            next.processView()
        }

        suspend fun latest() = paging.withLock {
            history?.close()
            history = null
        }

        suspend fun leave() {
            thread.leave()
            cursor.cancel()
            observer.cancelAndJoin()
            cursor.close()
            releaseHistory()
            thread.close()
        }
    }

    suspend fun command(session: SessionHandle, id: String, action: String, argument: String): String? {
        val generation = session.id().generation
        if (action == "open" || action == "leave") {
            selection.withLock {
                val previous = opening
                if (action == "leave" && (previous?.id != id || previous.generation != generation ||
                    previous.token != argument)) return null
                opening = null
                previous?.leave()
                if (action == "open") opening = Opening(generation, id, argument, session.openBot(id))
            }
            return null
        }
        val current = requireOpening(generation, id)
        when (action) {
            "earlier" -> return current.earlier()
            "latest" -> current.latest()
            "stop" -> current.thread.stop()
            "close" -> current.thread.closePermanently()
            "rename" -> current.thread.rename(argument)
            "release" -> current.thread.releaseComposition(argument)
            else -> throw HostFailure("unavailable")
        }
        return null
    }

    private suspend fun requireOpening(generation: String, id: String): Opening = selection.withLock {
        opening?.takeIf { it.generation == generation && it.id == id } ?: throw HostFailure("stale_operation")
    }

    suspend fun thread(generation: String, id: String): BotThread = requireOpening(generation, id).thread

    suspend fun clear() = selection.withLock {
        opening?.leave()
        opening = null
    }

    fun shutdown() { scope.launch { clear(); scope.cancel() } }
}
