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
            catch (_: Exception) { Incoming.post(UnavailableEntry()) }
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
                Incoming.post(PairingEntry(value))
            }
            Intent.ACTION_SEND, Intent.ACTION_SEND_MULTIPLE -> {
                val text = input.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString().orEmpty()
                require(text.length <= 60_000 && !text.contains("om://p/", ignoreCase = true))
                val items = if (input.action == Intent.ACTION_SEND)
                    listOfNotNull(input.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))
                else input.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty()
                require(text.isNotBlank() || items.isNotEmpty())
                val files = Incoming.files(application).importDocuments(items, photo = input.type?.startsWith("image/") == true)
                Incoming.post(SharedContent(text, files))
            }
            else -> throw IllegalArgumentException()
        }
    }
}
