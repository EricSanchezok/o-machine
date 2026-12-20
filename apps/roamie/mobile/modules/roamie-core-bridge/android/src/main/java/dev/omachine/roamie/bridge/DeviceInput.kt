// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Activity
import android.content.ClipboardManager
import android.content.Intent
import android.os.Looper
import android.provider.MediaStore
import com.journeyapps.barcodescanner.ScanIntentResult
import com.journeyapps.barcodescanner.ScanOptions
import expo.modules.kotlin.events.OnActivityResultPayload
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.o_machine_roamie_ffi.previewPairing
import java.util.concurrent.atomic.AtomicReference

/** Android intents and unredeemed tickets never enter the React Native event bus. */
internal class DeviceInput(private val files: PrivateMedia, private val activity: () -> Activity) {
    private val pending = AtomicReference<CompletableDeferred<OnActivityResultPayload>?>(null)
    private val ticket = AtomicReference<String?>(null)

    fun onResult(payload: OnActivityResultPayload) {
        if (payload.requestCode == REQUEST) pending.getAndSet(null)?.complete(payload)
    }

    fun close() {
        pending.getAndSet(null)?.cancel()
        ticket.set(null)
    }

    @Suppress("DEPRECATION")
    private suspend fun launch(intent: Intent): OnActivityResultPayload? {
        val result = CompletableDeferred<OnActivityResultPayload>()
        if (!pending.compareAndSet(null, result)) throw HostFailure("at_capacity")
        return try {
            withContext(Dispatchers.Main) { activity().startActivityForResult(intent, REQUEST) }
            result.await().takeIf { it.resultCode == Activity.RESULT_OK }
        } finally { pending.compareAndSet(result, null) }
    }

    suspend fun preview(source: String): Map<String, Any>? {
        ticket.set(null)
        val value = when (source) {
            "paste" -> withContext(Dispatchers.Main) {
                val clip = activity().getSystemService(ClipboardManager::class.java)?.primaryClip
                clip?.takeIf { it.itemCount == 1 }?.getItemAt(0)?.text?.toString()
            }
            "scan" -> {
                val intent = withContext(Dispatchers.Main) {
                    ScanOptions().setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                        .setBeepEnabled(false).setOrientationLocked(false).createScanIntent(activity())
                }
                val result = launch(intent) ?: return null
                ScanIntentResult.parseActivityResult(result.resultCode, result.data).contents
            }
            "link" -> Incoming.takeTicket()
            else -> null
        }?.trim()?.takeIf { it.length <= 16_384 } ?: throw HostFailure("invalid_pairing_ticket")
        val preview = previewPairing(value, System.currentTimeMillis())
        ticket.set(value)
        return mapOf("machine_id" to preview.machineId, "expires_at_ms" to preview.expiresAtMs)
    }

    suspend fun resolve(accept: Boolean, host: RuntimeHost) {
        val uri = ticket.getAndSet(null) ?: throw HostFailure("invalid_pairing_ticket")
        if (accept) host.redeem(uri)
    }

    suspend fun pick(source: String): List<Map<String, Any>> {
        if (source == "camera") {
            val capture = files.createPhoto()
            try {
                val intent = Intent(MediaStore.ACTION_IMAGE_CAPTURE)
                    .putExtra(MediaStore.EXTRA_OUTPUT, files.uri(capture))
                    .addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION or Intent.FLAG_GRANT_READ_URI_PERMISSION)
                if (launch(intent) == null) return emptyList()
                return listOf(files.importCamera(capture))
            } finally { capture.delete() }
        }
        if (source != "photo" && source != "file") throw HostFailure("invalid_attachment")
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = if (source == "photo") "image/*" else "*/*"
            putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
        }
        val result = launch(intent)?.data ?: return emptyList()
        val clips = result.clipData
        val uris = if (clips == null) listOfNotNull(result.data)
            else (0 until clips.itemCount).map { clips.getItemAt(it).uri }
        return files.importDocuments(uris.distinct(), source == "photo")
    }

    private companion object { const val REQUEST = 47102 }
}
