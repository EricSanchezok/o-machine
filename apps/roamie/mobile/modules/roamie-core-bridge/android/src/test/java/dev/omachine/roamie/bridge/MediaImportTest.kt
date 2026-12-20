// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import uniffi.o_machine_roamie_ffi.MediaIoFailure
import java.io.File
import java.nio.file.Files
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith

class MediaImportTest {
    @Test fun providerNamesAreLabelsAndPackageInstallersNeverOpen() {
        assertEquals("plan.pdf", mediaDisplayName("remote/dir\\p\u202el\u2069an.p\u0000df"))
        assertEquals("file", mediaDisplayName(".."))
        assertEquals(179, mediaDisplayName("x".repeat(179) + "🚁").length)
        assertEquals("image/png", mediaType(" Image/PnG ; ignored=true"))
        assertEquals("application/octet-stream", mediaType("*/*"))
        assertEquals("bin", previewSuffix("no-extension", "text/plain"))
        assertEquals("jpg", previewSuffix("photo.JpG", "image/jpeg"))
        assertFailsWith<HostFailure> { previewSuffix("file.A\u202epK ", "text/plain") }
        val installer = mediaType(" APPLICATION/vnd.android.package-archive; v=2")
        assertFailsWith<HostFailure> { previewSuffix("notes.txt", installer) }
    }

    @Test fun copyingIsBoundedByTheRemainingBatchBudget() = withTarget { target ->
        val content = ByteArray(128_000) { it.toByte() }
        assertFailsWith<HostFailure> { copyAttachment(content.inputStream(), target, 127_999) }
        assertFailsWith<HostFailure> { copyAttachment(byteArrayOf().inputStream(), target, 1) }
        assertEquals(128_000L, copyAttachment(content.inputStream(), target, 128_000))
        assertContentEquals(content, target.readBytes())
    }

    @Test fun previewRejectsChangedSizeGapsTruncationAndLateWrites() = withTarget { target ->
        PreviewWriter(target).use { writer ->
            writer.write(0u, 3u, byteArrayOf(1))
            assertFailsWith<MediaIoFailure> { writer.write(2u, 3u, byteArrayOf(3)) }
            assertFailsWith<MediaIoFailure> { writer.write(1u, 4u, byteArrayOf(2)) }
            assertFailsWith<MediaIoFailure> { writer.write(1u, 3u, byteArrayOf()) }
            assertFailsWith<HostFailure> { writer.finish() }
        }
        PreviewWriter(target).use { writer ->
            writer.write(0u, 3u, byteArrayOf(1))
            writer.write(1u, 3u, byteArrayOf(2, 3))
            writer.finish()
            assertFailsWith<MediaIoFailure> { writer.write(3u, 3u, byteArrayOf(4)) }
            assertContentEquals(byteArrayOf(1, 2, 3), target.readBytes())
        }
    }

    private fun withTarget(test: (File) -> Unit) {
        val target = Files.createTempFile("roamie-media", ".tmp").toFile()
        try { test(target) } finally { target.delete() }
    }
}
