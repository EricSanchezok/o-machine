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
import kotlin.test.assertFalse
import kotlin.test.assertTrue

class MediaImportTest {
    @Test fun providerNamesAreLabelsAndMimeParametersAreIgnored() {
        assertEquals("plan.pdf", mediaDisplayName("remote/dir\\p\u202el\u2069an.p\u0000df"))
        assertEquals("file", mediaDisplayName(".."))
        assertEquals(179, mediaDisplayName("x".repeat(179) + "🚁").length)
        assertEquals("image/png", mediaType(" Image/PnG ; ignored=true"))
        assertEquals("application/octet-stream", mediaType("*/*"))
        assertEquals("image/png", mediaType(" Image/Png ; name=" + "a".repeat(200)))
        assertEquals("file.ApK", mediaDisplayName("file.A\u202epK "))
    }

    @Test fun exportLabelsKeepOnlyTheVerifiedSuffixAndFitTheFileSystem() {
        assertEquals("report.pdf", exportLabel("../report.csv", "pdf"))
        assertEquals("PDF 文档.pdf", exportLabel("PDF 文档", "pdf"))
        assertEquals("notes.txt", exportLabel("notes.html", "txt"))
        assertEquals("Roamie.bin", exportLabel(".hidden.file", "bin"))
        val label = exportLabel("🚁".repeat(60) + ".pdf", "pdf")
        assertEquals("🚁".repeat(50) + ".pdf", label)
    }

    @Test fun copyingIsBoundedByTheRemainingBatchBudget() = withTarget { target ->
        val content = ByteArray(128_000) { it.toByte() }
        assertFailsWith<HostFailure> { copyAttachment(content.inputStream(), target, 127_999) }
        assertFailsWith<HostFailure> { copyAttachment(byteArrayOf().inputStream(), target, 1) }
        assertEquals(128_000L, copyAttachment(content.inputStream(), target, 128_000))
        assertContentEquals(content, target.readBytes())
    }

    @Test fun originalWriterRejectsChangedSizeGapsTruncationAndLateWrites() = withTarget { target ->
        OriginalWriter(target).use { writer ->
            writer.write(0u, 3u, byteArrayOf(1))
            assertFailsWith<MediaIoFailure> { writer.write(2u, 3u, byteArrayOf(3)) }
            assertFailsWith<MediaIoFailure> { writer.write(1u, 4u, byteArrayOf(2)) }
            assertFailsWith<MediaIoFailure> { writer.write(1u, 3u, byteArrayOf()) }
            assertFailsWith<HostFailure> { writer.finish() }
        }
        OriginalWriter(target).use { writer ->
            writer.write(0u, 3u, byteArrayOf(1))
            writer.write(1u, 3u, byteArrayOf(2, 3))
            writer.finish()
            assertFailsWith<MediaIoFailure> { writer.write(3u, 3u, byteArrayOf(4)) }
            assertContentEquals(byteArrayOf(1, 2, 3), target.readBytes())
        }
    }

    @Test fun photoOptimizationEligibilityFollowsResolvedMimeType() {
        assertTrue(isOptimizablePhoto("image/jpeg"))
        assertTrue(isOptimizablePhoto("image/png"))
        assertTrue(isOptimizablePhoto("image/webp"))
        assertFalse(isOptimizablePhoto("image/gif"))
        assertFalse(isOptimizablePhoto("application/pdf"))
        assertFalse(isOptimizablePhoto("application/octet-stream"))
    }

    @Test fun sweepingTemporaryMediaClearsPlaintextPreviewsAndOrphansWhileSparingActiveFiles() {
        val root = Files.createTempDirectory("roamie-sweep").toFile()
        try {
            val previewDir = File(root, "roamie-previews").apply { mkdirs() }
            val attachDir = File(root, "roamie-attachments").apply { mkdirs() }
            val decryptedPreview = File(previewDir, "view.pdf").apply { writeText("secret") }
            val activeCamera = File(previewDir, "camera-1.jpg").apply { writeText("camera") }
            val orphanAttachment = File(attachDir, "picked-orphan.bin").apply { writeText("orphan") }
            val activeAttachment = File(attachDir, "picked-live.bin").apply { writeText("live") }
            val copyingAttachment = File(attachDir, "picked-copy.bin").apply { writeText("copy") }

            sweepTemporaryFiles(
                previewDir = previewDir,
                attachmentDir = attachDir,
                referenced = setOf(canonicalFile(activeAttachment)),
                inFlight = setOf(canonicalFile(activeCamera), canonicalFile(copyingAttachment)),
            )

            assertFalse(decryptedPreview.exists())
            assertFalse(orphanAttachment.exists())
            assertTrue(activeCamera.exists())
            assertTrue(activeAttachment.exists())
            assertTrue(copyingAttachment.exists())
        } finally {
            root.deleteRecursively()
        }
    }

    private fun withTarget(test: (File) -> Unit) {
        val target = Files.createTempFile("roamie-media", ".tmp").toFile()
        try { test(target) } finally { target.delete() }
    }
}
