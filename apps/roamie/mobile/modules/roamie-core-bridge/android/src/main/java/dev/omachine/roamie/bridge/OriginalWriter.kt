// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import uniffi.o_machine_roamie_ffi.MediaIoFailure
import uniffi.o_machine_roamie_ffi.MediaWriter
import java.io.Closeable
import java.io.File
import java.io.IOException

/** A closed, partial or out-of-order file cannot become a viewer grant. */
internal class OriginalWriter(target: File) : MediaWriter, Closeable {
    private val output = target.outputStream()
    private var total: ULong? = null
    private var written = 0uL
    private var closed = false

    @Synchronized
    override fun write(offset: ULong, totalBytes: ULong, bytes: ByteArray) {
        if (closed || bytes.isEmpty() || offset != written || totalBytes > MAX_IMPORT_BYTES.toULong() ||
            offset > totalBytes || bytes.size.toULong() > totalBytes - offset ||
            (total != null && total != totalBytes)) {
            throw MediaIoFailure.Unavailable()
        }
        try { output.write(bytes) } catch (_: IOException) { throw MediaIoFailure.Unavailable() }
        total = totalBytes
        written += bytes.size.toULong()
    }

    @Synchronized
    fun finish() {
        if (closed || written == 0uL || written != total) throw HostFailure(HostFailureCode.INVALID_ATTACHMENT)
        close()
    }

    @Synchronized
    override fun close() {
        if (closed) return
        closed = true
        output.close()
    }
}
