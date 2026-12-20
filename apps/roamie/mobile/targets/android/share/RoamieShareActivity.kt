// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Explicitly terminate external intents here so the React activity never sees raw URLs or grants. */
class RoamieShareActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) { finish(); return }
        lifecycleScope.launch {
            try { withContext(Dispatchers.IO) { parse(intent) } }
            catch (_: Exception) { Incoming.post(mapOf("kind" to "unavailable")) }
            intent = Intent()
            packageManager.getLaunchIntentForPackage(packageName)?.let { launch ->
                startActivity(launch.addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP))
            }
            finish()
        }
    }

    @Suppress("DEPRECATION")
    private fun parse(input: Intent) {
        when (input.action) {
            Intent.ACTION_VIEW -> {
                val value = input.dataString ?: throw IllegalArgumentException()
                require(value.startsWith("om://p/") && value.length <= 16_384)
                Incoming.post(mapOf("kind" to "pair", "id" to localId()), ticket = value)
            }
            Intent.ACTION_SEND, Intent.ACTION_SEND_MULTIPLE -> {
                val text = input.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString().orEmpty()
                require(text.length <= 60_000 && !text.contains("om://p/", ignoreCase = true))
                val items = if (input.action == Intent.ACTION_SEND)
                    listOfNotNull(input.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))
                else input.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty()
                require(text.isNotBlank() || items.isNotEmpty())
                val files = Incoming.files(application).importDocuments(items, photo = input.type?.startsWith("image/") == true)
                val share = SharedContent(localId(), text, files)
                Incoming.post(share.preview(), share = share)
            }
            else -> throw IllegalArgumentException()
        }
    }
}

internal data class SharedContent(val id: String, val text: String, val files: List<Map<String, Any>>) {
    val fileIds get() = files.map { it.getValue("id") as String }
    fun preview() = mapOf("kind" to "share", "id" to id, "text" to text, "files" to files)
}

internal object Incoming {
    private class Entry(val payload: Map<String, Any>, val ticket: String?, val share: SharedContent?, val hint: String?)
    private val queue = ArrayDeque<Entry>()
    private var currentNotification: Pair<String, String>? = null
    private var currentTicket: Entry? = null
    private var currentShare: SharedContent? = null
    @Volatile var notify: (() -> Unit)? = null
    private var media: PrivateMedia? = null

    @Synchronized
    fun files(context: android.content.Context): PrivateMedia {
        return media ?: PrivateMedia(context.applicationContext).also { media = it }
    }

    @Synchronized fun takeTicket(id: String?): String {
        val item = currentTicket?.takeIf { it.payload["id"] == id } ?: throw HostFailure("stale_operation")
        currentTicket = null
        return checkNotNull(item.ticket)
    }

    @Synchronized fun claimShare(id: String): SharedContent {
        val share = currentShare?.takeIf { it.id == id } ?: throw HostFailure("stale_operation")
        currentShare = null
        return share
    }

    @Synchronized fun takeNotification(id: String): String {
        val item = currentNotification?.takeIf { it.first == id } ?: throw HostFailure("stale_operation")
        currentNotification = null
        return item.second
    }

    fun post(payload: Map<String, Any>, ticket: String? = null, share: SharedContent? = null, hint: String? = null) {
        synchronized(this) {
            if (queue.size >= 4) {
                share?.fileIds?.forEach { media?.release(it) }
                return
            }
            queue.addLast(Entry(payload, ticket, share, hint))
        }
        notify?.invoke()
    }

    @Synchronized
    fun next(): Map<String, Any>? {
        currentShare?.let { return it.preview() }
        currentTicket?.let { return it.payload }
        currentNotification?.let { return mapOf("kind" to "notification", "id" to it.first) }
        val entry = queue.removeFirstOrNull() ?: return null
        currentNotification = entry.hint?.let { Pair(entry.payload.getValue("id") as String, it) }
        currentTicket = entry.takeIf { it.ticket != null }
        currentShare = entry.share
        return entry.payload
    }
}
